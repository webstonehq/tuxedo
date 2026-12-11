//! Headless capture server. `tuxedo serve` runs it in the foreground until
//! interrupted; `tuxedo serve start|stop|status` manage a detached copy.
//!
//! Every headless server holds an exclusive lock on `serve.lock` in
//! `${XDG_STATE_HOME:-$HOME/.local/state}/tuxedo` for its whole life, taken
//! before it binds, and records itself in `serve.pid` beside it (pid, port,
//! token, URL, todo file); a detached server logs to `serve.log` there too.
//! The lock is the liveness test: the OS releases it when the process exits,
//! however it exits, so a pidfile nobody holds the lock for is stale and is
//! discarded (`stop` never signals a reused pid), while a busy server that
//! doesn't answer the token-gated `/pid` probe in time is still reported, as
//! not responding, instead of being forgotten. The lock also makes a second
//! concurrent start fail fast.
//!
//! Without a TUI to drain `inbox.txt`, the headless server merges it itself
//! every second through [`Store::drain_inbox`] — the same pipeline, inbox
//! lock, and after-mutation hook as the TUI.

use std::fs::{self, File, OpenOptions, TryLockError};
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
const LOCKFILE: &str = "serve.lock";
const DRAIN_INTERVAL: Duration = Duration::from_secs(1);
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(50);
/// A starting server retries the lifetime lock this often, this many times,
/// so a status check holding it for an instant isn't taken for a server.
const LOCK_RETRY: Duration = Duration::from_millis(25);
const LOCK_ATTEMPTS: usize = 10;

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
    let (Server::Running(state) | Server::NotResponding(state)) = lookup(dir) else {
        return None;
    };
    if cli::canonical(&state.todo) != cli::canonical(todo_path) {
        return None;
    }
    state.share_info().ok()
}

/// What the state directory says about the headless server.
#[derive(Debug)]
enum Server {
    /// No process holds the lifetime lock.
    Stopped,
    /// A process holds the lock but hasn't written its pidfile yet.
    Starting,
    /// The server answered `/pid` with its recorded pid.
    Running(ServerState),
    /// The server is alive (it holds the lock) but its `/pid` didn't answer
    /// in time: busy or wedged.
    NotResponding(ServerState),
}

/// Look up the headless server recorded in `dir`. A pidfile no process
/// holds the lifetime lock for is stale: it's removed.
fn lookup(dir: &Path) -> Server {
    let pidfile = dir.join(PIDFILE);
    let recorded = || {
        fs::read_to_string(&pidfile)
            .ok()
            .and_then(|body| ServerState::parse(&body))
    };
    match lock_held(dir) {
        Ok(false) => {
            let _ = fs::remove_file(&pidfile);
            Server::Stopped
        }
        Ok(true) => match recorded() {
            None => Server::Starting,
            Some(state) if probe_pid(state.port, &state.token) == Some(state.pid) => {
                Server::Running(state)
            }
            Some(state) => Server::NotResponding(state),
        },
        // The lock can't be checked: trust only a server that proves itself,
        // and leave the pidfile alone.
        Err(_) => match recorded() {
            Some(state) if probe_pid(state.port, &state.token) == Some(state.pid) => {
                Server::Running(state)
            }
            _ => Server::Stopped,
        },
    }
}

/// Whether some process holds `dir`'s lifetime lock. Never creates the lock
/// file; holds the lock only for the instant it takes to test it.
fn lock_held(dir: &Path) -> io::Result<bool> {
    let file = match OpenOptions::new().read(true).open(dir.join(LOCKFILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        // Released when `file` drops.
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Take `dir`'s lifetime lock; it's held as long as the returned file stays
/// open. `None` when another server holds it.
fn acquire_lifetime_lock(dir: &Path) -> io::Result<Option<File>> {
    create_private_dir(dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCKFILE))?;
    for _ in 0..LOCK_ATTEMPTS {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) => thread::sleep(LOCK_RETRY),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
    Ok(None)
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

/// Create `dir` (the state dir, which holds the token-bearing pidfile and
/// log) as 0700, tightening it if it already exists with group or other
/// access (see [`make_private`]). Its parents get the default mode.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {
            #[cfg(unix)]
            make_private(dir, 0o700, fs::metadata(dir)?, |perms| {
                fs::set_permissions(dir, perms)
            })?;
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Open the server log, private like the pidfile: the share URL (with its
/// token) is printed into it. An existing log with group or other access is
/// tightened to 0600 (see [`make_private`]). Each run starts a fresh log, so
/// it can't grow without bound: the file is opened for writing and
/// truncated, not appended to (Windows refuses `set_len` on an append-only
/// handle). The child's stdout and stderr dup this one handle, so they
/// share its offset.
/// Truncate (and make private) the log at `path`, then return an
/// append-mode handle for the server's stdout/stderr, so writes keep landing
/// at the end even after someone truncates the file externally. Rust refuses
/// `append` with `truncate` in one open, hence the short-lived first handle.
fn open_log(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let truncated = opts.open(path)?;
    #[cfg(unix)]
    make_private(path, 0o600, truncated.metadata()?, |perms| {
        truncated.set_permissions(perms)
    })?;
    drop(truncated);
    OpenOptions::new().append(true).open(path)
}

/// Give the existing `path` (whose metadata is `meta`) `mode` through
/// `chmod`, but only when it grants group or other access: a mode the user
/// already made private is left alone. When the chmod is refused (owned by
/// someone else, a filesystem without modes), warn and carry on rather than
/// fail startup over a mode we can't change.
#[cfg(unix)]
fn make_private(
    path: &Path,
    mode: u32,
    meta: fs::Metadata,
    chmod: impl FnOnce(fs::Permissions) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o077 == 0 {
        return Ok(());
    }
    match chmod(fs::Permissions::from_mode(mode)) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) =>
        {
            // Also runs in the detached server, whose stderr is serve.log:
            // `eprintln!` would panic (and abort) on a full disk.
            let _ = writeln!(
                io::stderr().lock(),
                "tuxedo: warning: cannot restrict {} to {mode:o}: {e}",
                path.display()
            );
            Ok(())
        }
        other => other,
    }
}

fn write_state(dir: &Path, state: &ServerState) -> io::Result<()> {
    create_private_dir(dir)?;
    let tmp = dir.join(format!(".{PIDFILE}.tmp.{}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    // The pidfile carries the share token: keep it private like the URL.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&tmp)?.write_all(state.serialize().as_bytes())?;
    fs::rename(&tmp, dir.join(PIDFILE))
}

/// What one headless drain tick has to report.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Drained {
    /// Why the drain failed. Most failures recur every tick until fixed.
    pub error: Option<String>,
    /// What happened: merges, unparseable lines, a failed after hook.
    pub events: Vec<String>,
}

/// One headless drain tick: merge `inbox.txt` (or a staging file left by an
/// interrupted drain) into `todo` through [`Store::drain_inbox`], like the
/// TUI drain: the `before_mutation` hook from `config` guards each capture,
/// `track_updated` applies, and the after-mutation hook runs afterwards.
/// `config` is only called when there is something to drain, so an idle
/// server doesn't re-read config every tick.
pub fn drain_once(todo: &Path, done: &Path, config: impl FnOnce() -> Config) -> Drained {
    if !inbox::path_for(todo).exists() && !inbox::staging_path_for(todo).exists() {
        return Drained::default();
    }
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    // No need to read todo.txt here: `drain_inbox` reconciles with disk under
    // the inbox lock right before it writes, so the captures are appended to
    // whatever the file holds then, edits made while hooks ran included.
    let mut store =
        Store::open_sync_with_done(todo.to_path_buf(), done.to_path_buf(), String::new(), today);
    let cfg = config();
    store.set_hooks(cfg.hooks);
    store.set_track_updated(cfg.track_updated.unwrap_or(false));
    store.set_complete_parent_with_subtasks(cfg.complete_parent_with_subtasks.unwrap_or(false));
    let report = store.drain_inbox();
    let mut events = Vec::new();
    match (report.merged, report.skipped) {
        (0, 0) => {}
        (0, skipped) => events.push(format!("inbox: {skipped} unparseable, nothing merged")),
        (merged, 0) => events.push(format!("merged {merged} from inbox")),
        (merged, skipped) => events.push(format!("merged {merged} from inbox ({skipped} skipped)")),
    }
    if let Some(run) = store.run_pending_hook()
        && run.report.failed()
    {
        events.push(run.report.diagnostic());
    }
    Drained {
        error: report.error,
        events,
    }
}

/// Logs a drain error once rather than on every tick it recurs: an error is
/// fresh when it differs from the previous tick's.
#[derive(Debug, Default)]
struct ErrorLog {
    last: Option<String>,
}

impl ErrorLog {
    /// `error`, unless the previous tick reported the same one.
    fn fresh(&mut self, error: Option<String>) -> Option<String> {
        if error == self.last {
            return None;
        }
        self.last.clone_from(&error);
        error
    }
}

/// `tuxedo serve [start|stop|status]` (`args` excludes `serve` and the global
/// `--search-up`, which arrives as `search_up`). Returns the process exit
/// code: a 0 becomes 1 when a stdout write failed for a reason other than a
/// closed pipe, so truncated output isn't reported as success.
pub fn run(args: &[String], search_up: bool) -> Result<i32> {
    let sub = match args {
        [] => None,
        [one] => Some(one.as_str()),
        _ => return Ok(usage_error()),
    };
    let code = match sub {
        None => foreground(search_up),
        Some("start") => start_background(search_up),
        Some("stop") => stop(),
        Some("status") => status(),
        Some("-h" | "--help" | "help") => {
            crate::outln!("{USAGE}");
            crate::outln!();
            crate::outln!("Captures land in inbox.txt beside the todo file (./todo.txt, or with");
            crate::outln!(
                "--search-up the nearest ancestor todo.txt, then $TODO_FILE / $TODO_DIR)"
            );
            crate::outln!("and are merged into it every second.");
            Ok(0)
        }
        Some(_) => Ok(usage_error()),
    }?;
    Ok(if code == 0 && crate::cmd::stdout_failed() {
        1
    } else {
        code
    })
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
    crate::outln!("Scan to capture into {}:", todo.display());
    crate::outln!();
    crate::outln!("{}", info.qr);
    crate::outln!("{}", info.url);
}

/// Take the lifetime lock, bind, record the pidfile, and drain the inbox
/// until the process is killed.
fn foreground(search_up: bool) -> Result<i32> {
    let dir = require_state_dir()?;
    let Some(_lock) = acquire_lifetime_lock(&dir)
        .with_context(|| format!("locking {}", dir.join(LOCKFILE).display()))?
    else {
        match lookup(&dir) {
            Server::Running(state) | Server::NotResponding(state) => eprintln!(
                "tuxedo: a capture server is already running (pid {}): {}",
                state.pid, state.url
            ),
            Server::Starting | Server::Stopped => {
                eprintln!("tuxedo: a capture server is already running");
            }
        }
        return Ok(1);
    };
    // Holding the lock means no other server is alive: any pidfile is stale.
    let _ = fs::remove_file(dir.join(PIDFILE));
    let cli::Resolved { todo, done } = resolve_todo(search_up)?;
    let info = super::start_with_config(todo.clone())?;
    if let Err(e) = super::persist(&info) {
        let _ = writeln!(io::stderr().lock(), "tuxedo: share config save failed: {e}");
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
    if let Some(notice) = super::port_fallback_notice(&info) {
        let _ = writeln!(io::stderr().lock(), "tuxedo: {notice}");
    }
    crate::outln!();
    crate::outln!("Serving until interrupted (Ctrl-C).");
    let _ = io::stdout().flush();
    // stdout and stderr are serve.log for a detached server: log with
    // `writeln!`, since `eprintln!` panics (aborting the server) on a full disk.
    let mut errors = ErrorLog::default();
    loop {
        thread::sleep(DRAIN_INTERVAL);
        let tick = drain_once(&todo, &done, Config::load);
        if let Some(err) = errors.fresh(tick.error) {
            let _ = writeln!(io::stderr().lock(), "tuxedo serve: {err}");
        }
        for event in tick.events {
            let _ = writeln!(io::stderr().lock(), "tuxedo serve: {event}");
        }
    }
}

/// Spawn a detached `tuxedo serve`, wait until it answers, print its QR.
fn start_background(search_up: bool) -> Result<i32> {
    let dir = require_state_dir()?;
    match lookup(&dir) {
        Server::Running(state) => {
            crate::outln!("tuxedo: capture server already running (pid {})", state.pid);
            print_share(&state.share_info()?, &state.todo);
            return Ok(0);
        }
        Server::NotResponding(state) => {
            eprintln!(
                "tuxedo: capture server already running (pid {}) but not responding on port {}; see {}",
                state.pid,
                state.port,
                dir.join(LOGFILE).display()
            );
            return Ok(1);
        }
        Server::Starting => {
            eprintln!("tuxedo: a capture server is already starting");
            return Ok(1);
        }
        Server::Stopped => {}
    }
    let cli::Resolved { todo, done } = resolve_todo(search_up)?;
    create_private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let log_path = dir.join(LOGFILE);
    let log = open_log(&log_path).with_context(|| format!("opening {}", log_path.display()))?;
    let mut cmd = Command::new(std::env::current_exe().context("locating the tuxedo binary")?);
    cmd.arg("serve")
        // Pin the files this invocation resolved, whatever the child's env.
        .env("TODO_FILE", &todo)
        .env("DONE_FILE", &done)
        .stdin(Stdio::null())
        .stdout(log.try_clone().context("duplicating log handle")?)
        .stderr(log);
    // Started from inside a hook, the server must not inherit the hook's
    // context: `TUXEDO_TODO_FILE` would make every drain skip the write lock.
    for var in crate::hooks::ENV_VARS {
        cmd.env_remove(var);
    }
    sys::detach(&mut cmd);
    let mut child = cmd.spawn().context("spawning the capture server")?;
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Server::Running(state) = lookup(&dir)
            && state.pid == child.id()
        {
            crate::outln!("tuxedo: capture server started (pid {})", state.pid);
            let info = state.share_info()?;
            print_share(&info, &state.todo);
            if let Some(notice) = super::port_fallback_notice(&info) {
                eprintln!("tuxedo: {notice}");
            }
            crate::outln!("log: {}", log_path.display());
            return Ok(0);
        }
        if let Some(status) = child.try_wait().context("checking the capture server")? {
            // A concurrent start won the lifetime lock: report its server.
            if let Server::Running(state) = lookup(&dir) {
                crate::outln!("tuxedo: capture server already running (pid {})", state.pid);
                print_share(&state.share_info()?, &state.todo);
                return Ok(0);
            }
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
    let state = match lookup(&dir) {
        Server::Running(state) => state,
        Server::NotResponding(state) => {
            crate::outln!(
                "tuxedo: capture server (pid {}) is not responding; stopping it anyway",
                state.pid
            );
            state
        }
        Server::Starting => {
            crate::outln!("tuxedo: a capture server is starting; try again in a moment");
            return Ok(1);
        }
        Server::Stopped => {
            crate::outln!("tuxedo: capture server is not running");
            return Ok(0);
        }
    };
    sys::terminate(state.pid)
        .with_context(|| format!("stopping capture server (pid {})", state.pid))?;
    let deadline = Instant::now() + STOP_TIMEOUT;
    // The server is gone once its lifetime lock is free.
    let alive = || match lock_held(&dir) {
        Ok(held) => held,
        Err(_) => probe_pid(state.port, &state.token) == Some(state.pid),
    };
    while alive() {
        if Instant::now() >= deadline {
            bail!("capture server (pid {}) did not stop", state.pid);
        }
        thread::sleep(POLL);
    }
    let _ = fs::remove_file(dir.join(PIDFILE));
    crate::outln!("tuxedo: capture server stopped (pid {})", state.pid);
    Ok(0)
}

fn status() -> Result<i32> {
    let dir = require_state_dir()?;
    match lookup(&dir) {
        Server::Running(state) => {
            crate::outln!(
                "tuxedo: capture server running (pid {}), capturing into {}",
                state.pid,
                state.todo.display()
            );
            crate::outln!("{}", state.url);
            Ok(0)
        }
        Server::NotResponding(state) => {
            crate::outln!(
                "tuxedo: capture server running (pid {}) but not responding on port {}, capturing into {}",
                state.pid,
                state.port,
                state.todo.display()
            );
            crate::outln!("{}", state.url);
            Ok(0)
        }
        Server::Starting => {
            crate::outln!("tuxedo: capture server is starting");
            Ok(0)
        }
        Server::Stopped => {
            crate::outln!("tuxedo: capture server is not running");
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
    /// pidfile under `pid`, holding the lifetime lock as a headless
    /// `tuxedo serve` would. The lock is held while the returned file lives.
    fn record_server(state_dir: &Path, todo: &Path, pid: u32) -> (ShareInfo, File) {
        let lock = acquire_lifetime_lock(state_dir)
            .unwrap()
            .expect("lock free");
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
        (info, lock)
    }

    /// A pidfile for `todo` naming a port nothing listens on.
    fn record_dead_port(dir: &Path, todo: &Path) -> ServerState {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let token = "a".repeat(64);
        let state = ServerState {
            pid: std::process::id(),
            port,
            url: format!("http://127.0.0.1:{port}/t/{token}/"),
            token,
            todo: todo.to_path_buf(),
        };
        write_state(dir, &state).unwrap();
        state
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
        let (info, _lock) = record_server(&dir, &todo, std::process::id());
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
        let _server = record_server(&dir, &todo, std::process::id());
        assert!(share_for_in(&dir, &other).is_none());
    }

    #[test]
    fn pidfile_without_a_lock_holder_is_stale() {
        // The port even answers with the recorded pid, but no process holds
        // the lifetime lock: the recorded server is gone.
        let dir = temp_dir("stale-lock");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "").unwrap();
        let (_info, lock) = record_server(&dir, &todo, std::process::id());
        drop(lock);
        assert!(matches!(lookup(&dir), Server::Stopped));
        assert!(!dir.join(PIDFILE).exists(), "stale pidfile is removed");
    }

    #[test]
    fn pidfile_for_a_dead_port_is_stale() {
        let dir = temp_dir("stale-port");
        record_dead_port(&dir, &dir.join("todo.txt"));
        assert!(matches!(lookup(&dir), Server::Stopped));
        assert!(!dir.join(PIDFILE).exists());
    }

    #[test]
    fn unresponsive_server_is_still_running() {
        // A server holding the lifetime lock whose `/pid` doesn't answer
        // (busy, wedged) must stay visible to status/stop and the TUI.
        let dir = temp_dir("unresponsive");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "").unwrap();
        let _lock = acquire_lifetime_lock(&dir).unwrap().expect("lock free");
        let recorded = record_dead_port(&dir, &todo);
        match lookup(&dir) {
            Server::NotResponding(state) => assert_eq!(state, recorded),
            other => panic!("expected NotResponding, got {other:?}"),
        }
        assert!(dir.join(PIDFILE).exists(), "live server's pidfile is kept");
        let shared = share_for_in(&dir, &todo).expect("busy server is still shared");
        assert_eq!(shared.url, recorded.url);
    }

    #[test]
    fn lifetime_lock_is_exclusive_until_released() {
        let dir = temp_dir("lifetime-lock");
        assert!(!lock_held(&dir).unwrap(), "no lock file, no server");
        let first = acquire_lifetime_lock(&dir).unwrap().expect("lock free");
        assert!(lock_held(&dir).unwrap());
        assert!(matches!(lookup(&dir), Server::Starting));
        assert!(
            acquire_lifetime_lock(&dir).unwrap().is_none(),
            "a second server fails fast"
        );
        drop(first);
        assert!(!lock_held(&dir).unwrap());
        assert!(acquire_lifetime_lock(&dir).unwrap().is_some());
    }

    #[test]
    fn repeated_drain_errors_are_logged_once() {
        let mut log = ErrorLog::default();
        let err = || Some("inbox write failed: denied".to_string());
        assert_eq!(log.fresh(err()), err());
        assert_eq!(log.fresh(err()), None);
        assert_eq!(log.fresh(Some("other".into())), Some("other".into()));
        assert_eq!(log.fresh(None), None);
        assert_eq!(
            log.fresh(err()),
            err(),
            "a recurrence after recovery is new"
        );
    }

    #[test]
    fn drain_once_merges_the_inbox_into_todo() {
        let dir = temp_dir("drain");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "existing\n").unwrap();
        assert_eq!(
            drain_once(&todo, &dir.join("done.txt"), Config::default),
            Drained::default(),
            "no inbox, nothing to do"
        );
        fs::write(dir.join("inbox.txt"), "buy milk\n").unwrap();
        let tick = drain_once(&todo, &dir.join("done.txt"), Config::default);
        assert_eq!(tick.error, None);
        assert_eq!(tick.events, ["merged 1 from inbox"]);
        let body = fs::read_to_string(&todo).unwrap();
        assert!(body.starts_with("existing\n"));
        assert!(body.contains("buy milk"));
        assert!(!dir.join("inbox.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn drain_once_keeps_a_todo_edit_made_while_the_guard_ran() {
        use crate::hooks::HookConfig;
        let dir = temp_dir("drain-race");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "existing\n").unwrap();
        // The guard stands in for a TUI/CLI write landing mid-drain.
        let guard = dir.join("guard.sh");
        crate::hooks::write_executable(
            &guard,
            "#!/bin/sh\necho 'edited meanwhile' >> \"$TUXEDO_TODO_FILE\"\n",
        );
        let cfg = || Config {
            hooks: HookConfig {
                before_mutation: Some(guard.clone()),
                ..HookConfig::default()
            },
            ..Config::default()
        };
        fs::write(dir.join("inbox.txt"), "buy milk\n").unwrap();
        let tick = drain_once(&todo, &dir.join("done.txt"), cfg);
        assert_eq!(tick.error, None);
        let body = fs::read_to_string(&todo).unwrap();
        assert!(body.starts_with("existing\nedited meanwhile\n"), "{body}");
        assert!(body.contains("buy milk"), "{body}");
    }

    #[cfg(unix)]
    #[test]
    fn drain_once_runs_the_before_hook_which_can_veto() {
        use crate::hooks::HookConfig;
        let dir = temp_dir("drain-guard");
        let todo = dir.join("todo.txt");
        fs::write(&todo, "existing\n").unwrap();
        let guard = dir.join("guard.sh");
        crate::hooks::write_executable(
            &guard,
            "#!/bin/sh\necho \"$TUXEDO_HOOK_EVENT\" >> \"$TUXEDO_ROOT/events\"\nif [ -e \"$TUXEDO_ROOT/deny\" ]; then echo no >&2; exit 1; fi\n",
        );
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
        let tick = drain_once(&todo, &dir.join("done.txt"), cfg);
        let err = tick.error.unwrap();
        assert!(err.contains("no"), "{err}");
        assert_eq!(fs::read_to_string(&todo).unwrap(), "existing\n");

        // A vetoed capture leaves the inbox for the rejected file.
        assert!(!dir.join("inbox.txt").exists());
        assert!(!inbox::staging_path_for(&todo).exists());
        assert!(
            fs::read_to_string(inbox::rejected_path_for(&todo))
                .unwrap()
                .contains("buy milk")
        );
        fs::remove_file(dir.join("deny")).unwrap();
        fs::write(dir.join("inbox.txt"), "buy milk\n").unwrap();
        let tick = drain_once(&todo, &dir.join("done.txt"), cfg);
        assert_eq!(tick.error, None);
        assert_eq!(tick.events, ["merged 1 from inbox"]);
        assert!(fs::read_to_string(&todo).unwrap().contains("buy milk"));
        assert_eq!(
            fs::read_to_string(dir.join("events")).unwrap(),
            "create\ncreate\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn state_dir_and_log_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("private");
        let dir = base.join("state").join("tuxedo");
        create_private_dir(&dir).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        create_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);

        let log = dir.join(LOGFILE);
        fs::write(&log, "old").unwrap();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
        open_log(&log).unwrap();
        assert_eq!(mode(&log), 0o600);
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "",
            "a new run truncates the log"
        );
        fs::remove_file(&log).unwrap();
        open_log(&log).unwrap();
        assert_eq!(mode(&log), 0o600);
    }

    #[test]
    fn open_log_handle_appends_after_an_external_truncate() {
        let dir = temp_dir("log-append");
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join(LOGFILE);
        let mut handle = open_log(&log).unwrap();
        handle.write_all(b"first line\n").unwrap();
        File::create(&log).unwrap();
        handle.write_all(b"after").unwrap();
        assert_eq!(fs::read(&log).unwrap(), b"after", "no NUL hole");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn make_private_skips_private_modes_and_survives_a_refused_chmod() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("make-private");
        fs::create_dir_all(&dir).unwrap();
        let meta = |mode| {
            fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
            fs::metadata(&dir).unwrap()
        };
        // Already private: no chmod at all (a deliberately tighter 0500 stays).
        make_private(&dir, 0o700, meta(0o700), |_| panic!("chmod on a 0700 dir")).unwrap();
        make_private(&dir, 0o700, meta(0o500), |_| panic!("chmod on a 0500 dir")).unwrap();
        // Group access: tightened to the requested mode.
        let mut asked = None;
        make_private(&dir, 0o700, meta(0o750), |p| {
            asked = Some(p.mode() & 0o777);
            Ok(())
        })
        .unwrap();
        assert_eq!(asked, Some(0o700));
        // A chmod the OS refuses (another owner's dir) doesn't fail startup…
        make_private(&dir, 0o700, meta(0o755), |_| {
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .unwrap();
        // …but other errors still do.
        assert!(make_private(&dir, 0o700, meta(0o755), |_| Err(io::Error::other("boom"))).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
