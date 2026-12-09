//! Headless capture server. `tuxedo serve` runs it in the foreground until
//! interrupted; `tuxedo serve start|stop|status` manage a detached copy.
//!
//! Every headless server records itself in a pidfile,
//! `${XDG_STATE_HOME:-$HOME/.local/state}/tuxedo/serve.pid`, holding its pid,
//! port, token, URL, and todo file; a detached server logs to `serve.log`
//! beside it. The pidfile is trusted only while the server on its port
//! answers the token-gated `/pid` route with the recorded pid, so a stale
//! file (crashed server, reused pid) is discarded instead of leading `stop`
//! to signal an unrelated process.
//!
//! Without a TUI to drain `inbox.txt`, the headless server merges it itself
//! every second through [`Store::drain_inbox`] — the same pipeline, inbox
//! lock, and after-mutation hook as the TUI.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};

use super::ShareInfo;
use crate::config::Config;
use crate::core::Store;
use crate::{cli, inbox};

const PIDFILE: &str = "serve.pid";
const LOGFILE: &str = "serve.log";
const DRAIN_INTERVAL: Duration = Duration::from_secs(1);
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(50);

const USAGE: &str = "usage: tuxedo serve           run the phone capture server in the foreground
       tuxedo serve start     run it in the background
       tuxedo serve stop      stop the background server
       tuxedo serve status    show whether it is running, and its URL";

/// What a pidfile records about a running headless server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerState {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub url: String,
    pub todo: PathBuf,
}

impl ServerState {
    fn serialize(&self) -> String {
        format!(
            "pid={}\nport={}\ntoken={}\nurl={}\ntodo={}\n",
            self.pid,
            self.port,
            self.token,
            self.url,
            self.todo.display()
        )
    }

    fn parse(s: &str) -> Option<Self> {
        let (mut pid, mut port, mut token, mut url, mut todo) = (None, None, None, None, None);
        for (key, value) in s.lines().filter_map(|l| l.split_once('=')) {
            match key {
                "pid" => pid = value.parse().ok(),
                "port" => port = value.parse().ok(),
                "token" => token = Some(value.to_string()),
                "url" => url = Some(value.to_string()),
                "todo" => todo = Some(PathBuf::from(value)),
                _ => {}
            }
        }
        Some(Self {
            pid: pid?,
            port: port?,
            token: token?,
            url: url?,
            todo: todo?,
        })
    }

    fn share_info(&self) -> Result<ShareInfo> {
        Ok(ShareInfo {
            url: self.url.clone(),
            qr: super::qr::render(&self.url).context("rendering QR")?,
            token: self.token.clone(),
            port: self.port,
        })
    }
}

/// `${XDG_STATE_HOME:-$HOME/.local/state}/tuxedo`: holds the pidfile and log.
pub fn state_dir() -> Option<PathBuf> {
    Some(crate::xdg::state_home()?.join("tuxedo"))
}

/// The share info of a running headless server that captures into
/// `todo_path`. The TUI's share key shows this instead of binding a second
/// server; a server for a different file doesn't count.
pub fn share_for(todo_path: &Path) -> Option<ShareInfo> {
    share_for_in(&state_dir()?, todo_path)
}

fn share_for_in(dir: &Path, todo_path: &Path) -> Option<ShareInfo> {
    let state = running_in(dir)?;
    if canonical(&state.todo) != canonical(todo_path) {
        return None;
    }
    state.share_info().ok()
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

/// The live server recorded in `dir`'s pidfile. A pidfile whose port doesn't
/// answer with its pid (or that can't be parsed) is stale: it's removed and
/// `None` returned.
fn running_in(dir: &Path) -> Option<ServerState> {
    let path = dir.join(PIDFILE);
    let body = fs::read_to_string(&path).ok()?;
    match ServerState::parse(&body) {
        Some(state) if probe_pid(state.port, &state.token) == Some(state.pid) => Some(state),
        _ => {
            let _ = fs::remove_file(&path);
            None
        }
    }
}

/// Ask the server on local `port` for its pid via the token-gated `/pid`
/// route. `None` when nothing listens, the token doesn't match (404), or the
/// reply is garbled.
fn probe_pid(port: u16, token: &str) -> Option<u32> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(PROBE_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(PROBE_TIMEOUT)).ok()?;
    // HTTP/1.0 so the server closes the connection after one response.
    write!(
        stream,
        "GET /t/{token}/pid HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    let (head, body) = response.split_once("\r\n\r\n")?;
    if head.split_whitespace().nth(1) != Some("200") {
        return None;
    }
    body.trim().parse().ok()
}

fn write_state(dir: &Path, state: &ServerState) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{PIDFILE}.tmp.{}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    // The pidfile carries the share token: keep it private like the URL.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&tmp)?.write_all(state.serialize().as_bytes())?;
    fs::rename(&tmp, dir.join(PIDFILE))
}

/// One headless drain tick: merge `inbox.txt` (or a staging file left by an
/// interrupted drain) into `todo` through [`Store::drain_inbox`], like the
/// TUI drain: the `before_mutation` hook from `config` may veto the merge,
/// `track_updated` applies, and the after-mutation hook runs afterwards.
/// `config` is only called when there is something to drain, so an idle
/// server doesn't re-read config every tick. Returns a log line when
/// something happened.
pub fn drain_once(todo: &Path, done: &Path, config: impl FnOnce() -> Config) -> Option<String> {
    if !inbox::path_for(todo).exists() && !inbox::staging_path_for(todo).exists() {
        return None;
    }
    let body = match fs::read_to_string(todo) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Some(format!("reading {}: {e}", todo.display())),
    };
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let mut store = Store::open_sync_with_done(todo.to_path_buf(), done.to_path_buf(), body, today);
    let cfg = config();
    store.set_hooks(cfg.hooks);
    store.set_track_updated(cfg.track_updated.unwrap_or(false));
    store.set_complete_parent_with_subtasks(cfg.complete_parent_with_subtasks.unwrap_or(false));
    let report = store.drain_inbox();
    let mut lines = Vec::new();
    if let Some(err) = report.error {
        lines.push(err);
    }
    match (report.merged, report.skipped) {
        (0, 0) => {}
        (0, skipped) => lines.push(format!("inbox: {skipped} unparseable, nothing merged")),
        (merged, 0) => lines.push(format!("merged {merged} from inbox")),
        (merged, skipped) => lines.push(format!("merged {merged} from inbox ({skipped} skipped)")),
    }
    if let Some(run) = store.run_pending_hook()
        && run.report.failed()
    {
        lines.push(run.report.diagnostic());
    }
    (!lines.is_empty()).then(|| lines.join("; "))
}

/// `tuxedo serve [start|stop|status]` (`args` excludes `serve` and the global
/// `--search-up`, which arrives as `search_up`). Returns the process exit
/// code.
pub fn run(args: &[String], search_up: bool) -> Result<i32> {
    let sub = match args {
        [] => None,
        [one] => Some(one.as_str()),
        _ => return Ok(usage_error()),
    };
    match sub {
        None => foreground(search_up),
        Some("start") => start_background(search_up),
        Some("stop") => stop(),
        Some("status") => status(),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            println!();
            println!("Captures land in inbox.txt beside the todo file (./todo.txt, or with");
            println!("--search-up the nearest ancestor todo.txt, then $TODO_FILE / $TODO_DIR)");
            println!("and are merged into it every second.");
            Ok(0)
        }
        Some(_) => Ok(usage_error()),
    }
}

fn usage_error() -> i32 {
    eprintln!("{USAGE}");
    2
}

fn require_state_dir() -> Result<PathBuf> {
    state_dir()
        .ok_or_else(|| anyhow!("cannot locate a state directory: set XDG_STATE_HOME or HOME"))
}

/// The todo file (canonicalized) and its done file, resolved like the
/// one-shot commands: `./todo.txt`, or with `search_up` the nearest ancestor
/// `todo.txt`, then `$TODO_FILE` / `$TODO_DIR` / `$DONE_FILE`.
fn resolve_todo(search_up: bool) -> Result<cli::Resolved> {
    match cli::resolve_target(None, search_up).context("resolving todo file")? {
        cli::Target::File(cli::Resolved { todo, done }) => {
            let todo =
                fs::canonicalize(&todo).with_context(|| format!("resolving {}", todo.display()))?;
            Ok(cli::Resolved { todo, done })
        }
        cli::Target::FirstRun => {
            bail!("no todo.txt in this directory; run from one or set TODO_FILE / TODO_DIR")
        }
    }
}

fn print_share(info: &ShareInfo, todo: &Path) {
    println!("Scan to capture into {}:", todo.display());
    println!();
    println!("{}", info.qr);
    println!("{}", info.url);
}

/// Bind, record the pidfile, and drain the inbox until the process is killed.
fn foreground(search_up: bool) -> Result<i32> {
    let dir = require_state_dir()?;
    if let Some(state) = running_in(&dir) {
        eprintln!(
            "tuxedo: a capture server is already running (pid {}): {}",
            state.pid, state.url
        );
        return Ok(1);
    }
    let cli::Resolved { todo, done } = resolve_todo(search_up)?;
    let info = super::start_with_config(todo.clone())?;
    if let Err(e) = super::persist(&info) {
        eprintln!("tuxedo: share config save failed: {e}");
    }
    let state = ServerState {
        pid: std::process::id(),
        port: info.port,
        token: info.token.clone(),
        url: info.url.clone(),
        todo: todo.clone(),
    };
    write_state(&dir, &state).context("writing pidfile")?;
    print_share(&info, &todo);
    println!();
    println!("Serving until interrupted (Ctrl-C).");
    let _ = io::stdout().flush();
    loop {
        thread::sleep(DRAIN_INTERVAL);
        if let Some(msg) = drain_once(&todo, &done, Config::load) {
            eprintln!("tuxedo serve: {msg}");
        }
    }
}

/// Spawn a detached `tuxedo serve`, wait until it answers, print its QR.
fn start_background(search_up: bool) -> Result<i32> {
    let dir = require_state_dir()?;
    if let Some(state) = running_in(&dir) {
        println!("tuxedo: capture server already running (pid {})", state.pid);
        print_share(&state.share_info()?, &state.todo);
        return Ok(0);
    }
    let cli::Resolved { todo, done } = resolve_todo(search_up)?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let log_path = dir.join(LOGFILE);
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("opening {}", log_path.display()))?;
    let mut cmd = Command::new(std::env::current_exe().context("locating the tuxedo binary")?);
    cmd.arg("serve")
        // Pin the files this invocation resolved, whatever the child's env.
        .env("TODO_FILE", &todo)
        .env("DONE_FILE", &done)
        .stdin(Stdio::null())
        .stdout(log.try_clone().context("duplicating log handle")?)
        .stderr(log);
    sys::detach(&mut cmd);
    let mut child = cmd.spawn().context("spawning the capture server")?;
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Some(state) = running_in(&dir)
            && state.pid == child.id()
        {
            println!("tuxedo: capture server started (pid {})", state.pid);
            print_share(&state.share_info()?, &state.todo);
            println!("log: {}", log_path.display());
            return Ok(0);
        }
        if let Some(status) = child.try_wait().context("checking the capture server")? {
            bail!(
                "capture server exited ({status}); see {}",
                log_path.display()
            );
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            bail!(
                "capture server did not come up within {}s; see {}",
                READY_TIMEOUT.as_secs(),
                log_path.display()
            );
        }
        thread::sleep(POLL);
    }
}

fn stop() -> Result<i32> {
    let dir = require_state_dir()?;
    let Some(state) = running_in(&dir) else {
        println!("tuxedo: capture server is not running");
        return Ok(0);
    };
    sys::terminate(state.pid)
        .with_context(|| format!("stopping capture server (pid {})", state.pid))?;
    let deadline = Instant::now() + STOP_TIMEOUT;
    while probe_pid(state.port, &state.token) == Some(state.pid) {
        if Instant::now() >= deadline {
            bail!("capture server (pid {}) did not stop", state.pid);
        }
        thread::sleep(POLL);
    }
    let _ = fs::remove_file(dir.join(PIDFILE));
    println!("tuxedo: capture server stopped (pid {})", state.pid);
    Ok(0)
}

fn status() -> Result<i32> {
    let dir = require_state_dir()?;
    match running_in(&dir) {
        Some(state) => {
            println!(
                "tuxedo: capture server running (pid {}), capturing into {}",
                state.pid,
                state.todo.display()
            );
            println!("{}", state.url);
            Ok(0)
        }
        None => {
            println!("tuxedo: capture server is not running");
            Ok(1)
        }
    }
}

#[cfg(unix)]
mod sys {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    unsafe extern "C" {
        fn setsid() -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
    }

    const SIGTERM: i32 = 15;

    /// Start the child in a new session: no controlling terminal, so closing
    /// the terminal or Ctrl-C in it doesn't reach the server.
    pub fn detach(cmd: &mut Command) {
        // SAFETY: the hook runs in the forked child before exec and only
        // calls setsid(2), which is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                if setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    pub fn terminate(pid: u32) -> io::Result<()> {
        let pid = i32::try_from(pid).map_err(io::Error::other)?;
        // SAFETY: kill(2) takes plain integers and only sends a signal.
        if unsafe { kill(pid, SIGTERM) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(windows)]
mod sys {
    use std::io;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    /// Start the child without a console and outside this console's Ctrl-C
    /// group, so closing the terminal doesn't reach the server.
    pub fn detach(cmd: &mut Command) {
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    pub fn terminate(pid: u32) -> io::Result<()> {
        let status = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("taskkill failed ({status})")))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tuxedo-daemon-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Bind an in-process server for `todo` and record it in `state_dir`'s
    /// pidfile under `pid`, as a headless `tuxedo serve` would.
    fn record_server(state_dir: &Path, todo: &Path, pid: u32) -> ShareInfo {
        let token = super::super::net::generate_token().unwrap();
        let info = super::super::start(todo.to_path_buf(), token, 0).unwrap();
        let state = ServerState {
            pid,
            port: info.port,
            token: info.token.clone(),
            url: info.url.clone(),
            todo: todo.to_path_buf(),
        };
        write_state(state_dir, &state).unwrap();
        info
    }

    #[test]
    fn state_round_trips_through_the_pidfile_format() {
        let state = ServerState {
            pid: 4242,
            port: 8080,
            token: "a".repeat(64),
            url: format!("http://192.168.1.2:8080/t/{}/", "a".repeat(64)),
            todo: PathBuf::from("/home/me/todo.txt"),
        };
        assert_eq!(ServerState::parse(&state.serialize()), Some(state));
        assert_eq!(ServerState::parse("pid=1\nport=2\n"), None);
    }

    #[test]
    fn tui_share_reuses_the_running_server_for_the_same_file() {
        let dir = temp_dir("share-same");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "").unwrap();
        let info = record_server(&dir, &todo, std::process::id());
        let shared = share_for_in(&dir, &todo).expect("running server is reused");
        assert_eq!(shared.url, info.url);
        assert_eq!(shared.port, info.port);
        assert!(shared.qr.contains('\n'));
        assert!(dir.join(PIDFILE).exists(), "live pidfile is kept");
    }

    #[test]
    fn tui_share_ignores_a_server_for_another_file() {
        let dir = temp_dir("share-other");
        let todo = dir.join("todo.txt");
        let other = dir.join("other.txt");
        fs::write(&todo, "").unwrap();
        fs::write(&other, "").unwrap();
        record_server(&dir, &todo, std::process::id());
        assert!(share_for_in(&dir, &other).is_none());
    }

    #[test]
    fn pidfile_with_a_reused_pid_is_stale() {
        // The port answers, but with a different pid than recorded — the
        // recorded process is gone and its pid may belong to anything now.
        let dir = temp_dir("stale-pid");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "").unwrap();
        record_server(&dir, &todo, std::process::id().wrapping_add(1));
        assert!(running_in(&dir).is_none());
        assert!(!dir.join(PIDFILE).exists(), "stale pidfile is removed");
    }

    #[test]
    fn pidfile_for_a_dead_port_is_stale() {
        let dir = temp_dir("stale-port");
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let state = ServerState {
            pid: std::process::id(),
            port,
            token: "a".repeat(64),
            url: "http://127.0.0.1/".into(),
            todo: dir.join("todo.txt"),
        };
        write_state(&dir, &state).unwrap();
        assert!(running_in(&dir).is_none());
        assert!(!dir.join(PIDFILE).exists());
    }

    #[test]
    fn drain_once_merges_the_inbox_into_todo() {
        let dir = temp_dir("drain");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "existing\n").unwrap();
        assert_eq!(
            drain_once(&todo, &dir.join("done.txt"), Config::default),
            None,
            "no inbox, nothing to do"
        );
        fs::write(dir.join("inbox.txt"), "buy milk\n").unwrap();
        let msg = drain_once(&todo, &dir.join("done.txt"), Config::default).unwrap();
        assert_eq!(msg, "merged 1 from inbox");
        let body = fs::read_to_string(&todo).unwrap();
        assert!(body.starts_with("existing\n"));
        assert!(body.contains("buy milk"));
        assert!(!dir.join("inbox.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn drain_once_runs_the_before_hook_which_can_veto() {
        use crate::hooks::HookConfig;
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("drain-guard");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "existing\n").unwrap();
        let guard = dir.join("guard.sh");
        fs::write(
            &guard,
            "#!/bin/sh\necho \"$TUXEDO_HOOK_EVENT\" >> \"$TUXEDO_ROOT/events\"\nif [ -e \"$TUXEDO_ROOT/deny\" ]; then echo no >&2; exit 1; fi\n",
        )
        .unwrap();
        fs::set_permissions(&guard, fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = || Config {
            hooks: HookConfig {
                before_mutation: Some(guard.clone()),
                ..HookConfig::default()
            },
            track_updated: Some(true),
            ..Config::default()
        };
        fs::write(dir.join("deny"), "").unwrap();
        fs::write(dir.join("inbox.txt"), "buy milk\n").unwrap();
        let msg = drain_once(&todo, &dir.join("done.txt"), cfg).unwrap();
        assert!(msg.contains("no"), "{msg}");
        assert_eq!(fs::read_to_string(&todo).unwrap(), "existing\n");

        // A vetoed batch is dropped, as in the TUI drain.
        assert!(!dir.join("inbox.txt").exists());
        fs::remove_file(dir.join("deny")).unwrap();
        fs::write(dir.join("inbox.txt"), "buy milk\n").unwrap();
        let msg = drain_once(&todo, &dir.join("done.txt"), cfg).unwrap();
        assert_eq!(msg, "merged 1 from inbox");
        assert!(fs::read_to_string(&todo).unwrap().contains("buy milk"));
        assert_eq!(
            fs::read_to_string(dir.join("events")).unwrap(),
            "create\ncreate\n"
        );
    }
}
