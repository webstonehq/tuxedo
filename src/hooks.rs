//! Pre/post-commit hook configuration and shell-free process execution.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Environment variables tuxedo sets for a hook. A process started from a
/// hook that must not act as part of it (the detached capture server)
/// removes them.
pub const ENV_VARS: [&str; 4] = [
    "TUXEDO_HOOK_EVENT",
    "TUXEDO_ROOT",
    "TUXEDO_TODO_FILE",
    "TUXEDO_DONE_FILE",
];

/// Most stderr read back from a failing before-hook; only its first
/// non-blank line is reported.
const STDERR_CAP: u64 = 64 * 1024;
/// How long the stdin writer gets to report its write done (or failed) after
/// the hook exits before the hook's leftover process group, still holding
/// the pipe, is killed. Generous, so a starved machine doesn't kill a
/// healthy hook's background jobs; a writer that is merely slow to be
/// scheduled has long since got EPIPE or written everything.
const WRITER_GRACE: Duration = Duration::from_millis(500);

/// A task mutation that can trigger a configured post-commit hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    Create,
    Update,
    Complete,
    Archive,
    Delete,
    Uncomplete,
    Undo,
    Redo,
    Unarchive,
}

impl HookEvent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Complete => "complete",
            Self::Archive => "archive",
            Self::Delete => "delete",
            Self::Uncomplete => "uncomplete",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::Unarchive => "unarchive",
        }
    }
}

/// Optional executable paths for the pre- and post-commit hooks.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HookConfig {
    /// Runs before a mutation is written; a non-zero exit vetoes it.
    pub before_mutation: Option<PathBuf>,
    pub after_mutation: Option<PathBuf>,
}

/// Paths exported to the hook process. All values must be absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookContext {
    pub root: PathBuf,
    pub todo_file: PathBuf,
    pub done_file: PathBuf,
}

/// Outcome of executing a configured hook. Child output is deliberately not
/// retained or rendered: scripts cannot contaminate the TUI or CLI JSON stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookExecution {
    Succeeded,
    InvalidPath,
    SpawnFailed,
    Exited(i32),
    Signaled,
    /// Waiting on the started process failed.
    WaitFailed,
    /// The hook ran past the timeout and was killed.
    TimedOut(Duration),
}

/// A presentation-free result queued by [`crate::core::Store`] after a hook
/// attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReport {
    pub event: HookEvent,
    pub script: PathBuf,
    pub execution: HookExecution,
}

impl HookReport {
    pub fn failed(&self) -> bool {
        self.execution != HookExecution::Succeeded
    }

    /// Stable, child-output-free diagnostic for TUI flashes and CLI stderr.
    pub fn diagnostic(&self) -> String {
        let event = self.event.as_str();
        let script = self.script.display();
        match self.execution {
            HookExecution::Succeeded => String::new(),
            HookExecution::InvalidPath => {
                format!("post-commit hook {event} failed: {script} is not an absolute path")
            }
            HookExecution::SpawnFailed => {
                format!("post-commit hook {event} failed: could not start {script}")
            }
            HookExecution::Exited(code) => {
                format!("post-commit hook {event} failed: {script} exited with status {code}")
            }
            HookExecution::Signaled => {
                format!("post-commit hook {event} failed: {script} terminated by signal")
            }
            HookExecution::WaitFailed => {
                format!("post-commit hook {event} failed: could not wait for {script}")
            }
            HookExecution::TimedOut(limit) => format!(
                "post-commit hook {event} failed: {script} killed after {}s timeout",
                limit.as_secs_f32()
            ),
        }
    }
}

/// How long a hook may run before tuxedo kills it. The TUI waits on the hook
/// synchronously so it can pick up any rewrite of the task files, so a hung
/// hook must not freeze it indefinitely.
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// Execute one configured hook without invoking a shell or passing task data.
/// Waits at most [`HOOK_TIMEOUT`].
pub fn run(event: HookEvent, script: &Path, context: &HookContext) -> HookReport {
    run_with_timeout(event, script, context, HOOK_TIMEOUT)
}

/// [`run`] with an explicit timeout. stdin, stdout and stderr are all null, so
/// the hook can never read the TUI's terminal, and a job it backgrounds
/// (`cmd &`) holds no pipe tuxedo waits on: only the hook process itself is
/// awaited. On timeout the hook's whole process group is killed.
pub fn run_with_timeout(
    event: HookEvent,
    script: &Path,
    context: &HookContext,
    timeout: Duration,
) -> HookReport {
    let execution = if !script.is_absolute() {
        HookExecution::InvalidPath
    } else {
        match command(event, script, context)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => wait_with_timeout(&mut child, timeout),
            Err(_) => HookExecution::SpawnFailed,
        }
    };
    HookReport {
        event,
        script: script.to_path_buf(),
        execution,
    }
}

/// Why a `before_mutation` hook stopped a mutation. [`Display`] prints just
/// the reason: the hook's first non-empty stderr line, or a description of
/// what went wrong.
///
/// [`Display`]: std::fmt::Display
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeforeHookError {
    /// The hook ran and exited with a non-zero status: a deliberate veto.
    Vetoed(String),
    /// The hook could not be run to completion: not an absolute path,
    /// stderr couldn't be captured, spawn or wait failed, it was killed by a
    /// signal, or it timed out.
    Failed(String),
}

impl std::fmt::Display for BeforeHookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Vetoed(reason) | Self::Failed(reason) => f.write_str(reason),
        }
    }
}

/// Run the `before_mutation` hook for a pending `event`, feeding `stdin` (the
/// affected task lines) to it. `Ok(())` means proceed; `Err` says whether the
/// hook vetoed or failed to run, see [`BeforeHookError`]. Waits at most
/// [`HOOK_TIMEOUT`].
pub fn run_before(
    event: HookEvent,
    script: &Path,
    context: &HookContext,
    stdin: String,
) -> Result<(), BeforeHookError> {
    run_before_with_timeout(event, script, context, stdin, HOOK_TIMEOUT)
}

/// [`run_before`] with an explicit timeout. stderr goes to a temporary file
/// rather than a pipe so a job the hook backgrounds can't keep tuxedo waiting
/// for EOF; stdin is written from a detached thread so a hook that never
/// reads it can't block tuxedo either.
pub fn run_before_with_timeout(
    event: HookEvent,
    script: &Path,
    context: &HookContext,
    stdin: String,
    timeout: Duration,
) -> Result<(), BeforeHookError> {
    run_before_tracked(event, script, context, stdin, timeout).0
}

/// [`run_before_with_timeout`], also returning the stdin writer thread so
/// tests can check it doesn't outlive a killed hook.
fn run_before_tracked(
    event: HookEvent,
    script: &Path,
    context: &HookContext,
    stdin: String,
    timeout: Duration,
) -> (
    Result<(), BeforeHookError>,
    Option<std::thread::JoinHandle<()>>,
) {
    use std::io::{Read, Seek, Write};

    if !script.is_absolute() {
        let reason = format!("{} is not an absolute path", script.display());
        return (Err(BeforeHookError::Failed(reason)), None);
    }
    let capture_failed =
        |e: std::io::Error| BeforeHookError::Failed(format!("could not capture hook stderr: {e}"));
    let (err_path, mut err_file) =
        match crate::editor::create_private_temp("tuxedo-hook-stderr-", "") {
            Ok(created) => created,
            Err(e) => return (Err(capture_failed(e)), None),
        };
    // Unlink right away: the open handles keep the file alive.
    let _ = std::fs::remove_file(&err_path);
    let child_err = match err_file.try_clone() {
        Ok(f) => f,
        Err(e) => return (Err(capture_failed(e)), None),
    };
    let spawned = command(event, script, context)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(child_err))
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(_) => {
            let reason = format!("could not start {}", script.display());
            return (Err(BeforeHookError::Failed(reason)), None);
        }
    };
    // A hook that exits without reading closes the pipe; the write error is
    // expected and harmless. On timeout the hook's whole process group is
    // killed, so no leftover reader keeps this thread blocked. When the hook
    // itself exits but something it started still holds the pipe without
    // reading, the group is killed as well once the writer has had a moment.
    // That only frees the writer when the holder is still in the hook's
    // process group: one that left it (`setsid`, a double fork) survives the
    // kill, and on Windows nothing is killed, so the writer thread and its
    // payload stay blocked until the holder exits or closes the pipe. Off
    // Unix the grace is therefore skipped.
    // The writer signals as soon as `write_all` returns, success or error,
    // rather than when its thread is scheduled to completion.
    let (written_tx, written) = std::sync::mpsc::channel::<()>();
    let writer = child.stdin.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let _ = pipe.write_all(stdin.as_bytes());
            let _ = written_tx.send(());
        })
    });
    let execution = wait_with_timeout(&mut child, timeout);
    // A disconnect (no writer: the stdin pipe was missing) also means
    // nothing is left blocked.
    if cfg!(unix)
        && writer.is_some()
        && !matches!(execution, HookExecution::TimedOut(_))
        && written.recv_timeout(WRITER_GRACE) == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    {
        kill_hook(&mut child);
    }
    if execution == HookExecution::Succeeded {
        return (Ok(()), writer);
    }
    let mut raw = Vec::new();
    let _ = err_file.rewind();
    let _ = (&mut err_file).take(STDERR_CAP).read_to_end(&mut raw);
    let captured = String::from_utf8_lossy(&raw);
    let reason = match captured.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(line) => line.to_string(),
        None => {
            let script = script.display();
            match execution {
                HookExecution::Exited(code) => format!("{script} exited with status {code}"),
                HookExecution::TimedOut(limit) => {
                    format!("{script} killed after {}s timeout", limit.as_secs_f32())
                }
                HookExecution::Signaled => format!("{script} terminated by signal"),
                _ => format!("could not wait for {script}"),
            }
        }
    };
    let err = match execution {
        HookExecution::Exited(_) => BeforeHookError::Vetoed(reason),
        _ => BeforeHookError::Failed(reason),
    };
    (Err(err), writer)
}

/// Shell-free command with the documented working directory and environment.
/// On Unix the hook leads a new process group, so a timeout can kill
/// everything it started (see [`kill_hook`]).
fn command(event: HookEvent, script: &Path, context: &HookContext) -> Command {
    let mut cmd = Command::new(script);
    cmd.current_dir(&context.root)
        .env("TUXEDO_HOOK_EVENT", event.as_str())
        .env("TUXEDO_ROOT", &context.root)
        .env("TUXEDO_TODO_FILE", &context.todo_file)
        .env("TUXEDO_DONE_FILE", &context.done_file);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd
}

fn wait_with_timeout(child: &mut Child, timeout: Duration) -> HookExecution {
    let deadline = Instant::now() + timeout;
    // Most hooks finish in a few milliseconds; back off from 1ms so quick
    // hooks add almost no latency while slow ones don't spin.
    let mut backoff = Duration::from_millis(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return HookExecution::Succeeded,
            Ok(Some(status)) => {
                return match status.code() {
                    Some(code) => HookExecution::Exited(code),
                    None => HookExecution::Signaled,
                };
            }
            Ok(None) => {}
            Err(_) => {
                kill_hook(child);
                let _ = child.wait();
                return HookExecution::WaitFailed;
            }
        }
        let now = Instant::now();
        if now >= deadline {
            kill_hook(child);
            let _ = child.wait();
            return HookExecution::TimedOut(timeout);
        }
        std::thread::sleep(backoff.min(deadline - now));
        backoff = (backoff * 2).min(Duration::from_millis(50));
    }
}

/// Kill a hook's whole process group on Unix (the hook is the group leader,
/// see [`command`]): a hook that timed out, or a `before_mutation` hook that
/// exited while something it started still holds its stdin pipe unread.
/// Either would otherwise keep the stdin writer thread blocked forever.
/// Off Unix only the hook process itself is killed.
fn kill_hook(child: &mut Child) {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        const SIGKILL: i32 = 9;
        // While the child is unreaped its pid (= its group id) can't have
        // been reused; after it was reaped, the group id stays reserved for
        // as long as any member (the only thing worth killing) is alive.
        if let Ok(pgid) = i32::try_from(child.id())
            // SAFETY: kill(2) takes plain integers and touches no memory.
            && unsafe { kill(-pgid, SIGKILL) } == 0
        {
            return;
        }
    }
    let _ = child.kill();
}

/// Fresh, canonicalized (`/var` → `/private/var` on macOS) temp directory so
/// paths compare equal to what a hook observes via `$PWD`.
#[cfg(all(test, unix))]
pub(crate) fn test_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tuxedo-hook-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create test directory");
    dir.canonicalize().expect("canonicalize test directory")
}

/// Write an executable `#!/bin/sh` script named `hook` into `dir`.
#[cfg(all(test, unix))]
pub(crate) fn write_test_script(dir: &Path, body: &str) -> PathBuf {
    let script = dir.join("hook");
    write_executable(&script, &format!("#!/bin/sh\n{body}\n"));
    script
}

/// Write an executable script without this process ever holding a writable
/// fd to it. Tests run on parallel threads: a sibling thread's fork inherits
/// every fd open at that moment until its exec, and exec'ing the script
/// while such a child lives fails with ETXTBSY. A `sh` child writes the
/// file instead, so no fd of ours can leak.
#[cfg(all(test, unix))]
pub(crate) fn write_executable(path: &Path, contents: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn sh to write script");
    child
        .stdin
        .take()
        .expect("sh stdin")
        .write_all(contents.as_bytes())
        .expect("write script body");
    let status = child.wait().expect("wait for sh");
    assert!(status.success(), "writing {} failed", path.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_scripts_are_reported_without_execution() {
        let context = HookContext {
            root: PathBuf::from("/tmp"),
            todo_file: PathBuf::from("/tmp/todo.txt"),
            done_file: PathBuf::from("/tmp/done.txt"),
        };
        let report = run(HookEvent::Create, Path::new("hooks/lint"), &context);
        assert_eq!(report.execution, HookExecution::InvalidPath);
        assert!(report.failed());
        assert!(report.diagnostic().contains("not an absolute path"));
    }

    #[cfg(unix)]
    fn context_for(dir: &Path) -> HookContext {
        HookContext {
            root: dir.to_path_buf(),
            todo_file: dir.join("todo.txt"),
            done_file: dir.join("done.txt"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn runner_sets_only_the_documented_context() {
        let dir = test_dir("context");
        let script = write_test_script(
            &dir,
            "printf '%s\\n%s\\n%s\\n%s\\n%s\\n' \"$PWD\" \"$TUXEDO_HOOK_EVENT\" \"$TUXEDO_ROOT\" \"$TUXEDO_TODO_FILE\" \"$TUXEDO_DONE_FILE\" > context",
        );
        let context = context_for(&dir);

        let report = run(HookEvent::Archive, &script, &context);
        assert_eq!(report.execution, HookExecution::Succeeded);
        assert_eq!(
            std::fs::read_to_string(dir.join("context")).expect("read hook context"),
            format!(
                "{}\narchive\n{}\n{}\n{}\n",
                dir.display(),
                dir.display(),
                context.todo_file.display(),
                context.done_file.display(),
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn backgrounded_job_does_not_delay_the_runner() {
        let dir = test_dir("background");
        let script = write_test_script(&dir, "sleep 3 &");

        let started = Instant::now();
        let report = run(HookEvent::Create, &script, &context_for(&dir));
        assert_eq!(report.execution, HookExecution::Succeeded);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "waited {:?} for a backgrounded job",
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn hung_hook_is_killed_at_the_timeout() {
        let dir = test_dir("timeout");
        let script = write_test_script(&dir, "exec sleep 30");
        let limit = Duration::from_millis(200);

        let started = Instant::now();
        let report = run_with_timeout(HookEvent::Update, &script, &context_for(&dir), limit);
        assert_eq!(report.execution, HookExecution::TimedOut(limit));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(report.failed());
        assert!(report.diagnostic().contains("killed after 0.2s timeout"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn before_hook_receives_lines_and_event_and_can_allow() {
        let dir = test_dir("before-allow");
        let script = write_test_script(&dir, "echo \"$TUXEDO_HOOK_EVENT\" > event; cat > lines");
        let result = run_before(
            HookEvent::Delete,
            &script,
            &context_for(&dir),
            "a\nb key:v\n".into(),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            std::fs::read_to_string(dir.join("event")).expect("event"),
            "delete\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("lines")).expect("lines"),
            "a\nb key:v\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn before_hook_veto_reports_first_stderr_line() {
        let dir = test_dir("before-veto");
        let script = write_test_script(
            &dir,
            "echo >&2\necho 'locked task' >&2\necho more >&2\nexit 3",
        );
        let result = run_before(
            HookEvent::Delete,
            &script,
            &context_for(&dir),
            String::new(),
        );
        assert_eq!(
            result,
            Err(BeforeHookError::Vetoed("locked task".to_string()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn before_hook_timeout_and_spawn_failure_veto() {
        let dir = test_dir("before-timeout");
        let script = write_test_script(&dir, "exec sleep 30");
        let limit = Duration::from_millis(200);
        let result = run_before_with_timeout(
            HookEvent::Create,
            &script,
            &context_for(&dir),
            String::new(),
            limit,
        );
        let err = result.expect_err("vetoed");
        assert!(matches!(err, BeforeHookError::Failed(_)), "{err:?}");
        assert!(err.to_string().contains("killed after 0.2s timeout"));
        let missing = dir.join("missing");
        let result = run_before(
            HookEvent::Create,
            &missing,
            &context_for(&dir),
            String::new(),
        );
        let err = result.expect_err("vetoed");
        assert!(matches!(err, BeforeHookError::Failed(_)), "{err:?}");
        assert!(err.to_string().contains("could not start"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_before_hook_fails_without_vetoing() {
        let context = HookContext {
            root: PathBuf::from("/tmp"),
            todo_file: PathBuf::from("/tmp/todo.txt"),
            done_file: PathBuf::from("/tmp/done.txt"),
        };
        let err = run_before(
            HookEvent::Create,
            Path::new("hooks/x"),
            &context,
            String::new(),
        )
        .expect_err("refused");
        assert_eq!(
            err,
            BeforeHookError::Failed("hooks/x is not an absolute path".into())
        );
        assert_eq!(err.to_string(), "hooks/x is not an absolute path");
    }

    #[cfg(unix)]
    #[test]
    fn succeeded_before_hook_does_not_strand_the_stdin_writer() {
        let dir = test_dir("before-bg-reader");
        // The hook exits 0 at once, leaving a background child that holds
        // the stdin pipe (on fd 3: an async command's own stdin is
        // /dev/null under dash) and never reads it.
        let script = write_test_script(&dir, "exec 3<&0\nsleep 30 &\nexit 0");
        let payload = "x".repeat(1 << 20);
        let (result, writer) = run_before_tracked(
            HookEvent::Create,
            &script,
            &context_for(&dir),
            payload,
            Duration::from_secs(5),
        );
        assert!(result.is_ok(), "{result:?}");
        let writer = writer.expect("stdin writer");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = writer.join();
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "stdin writer still blocked after the hook exited"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn timed_out_before_hook_takes_its_children_and_frees_the_stdin_writer() {
        let dir = test_dir("before-grandchild");
        // `sleep` is a child of the shell that inherits the stdin pipe and
        // never reads it; `; :` keeps the shell from exec'ing it.
        let script = write_test_script(&dir, "sleep 30; :");
        // Far beyond a pipe buffer, so the writer blocks until no reader
        // is left.
        let payload = "x".repeat(1 << 20);
        let (result, writer) = run_before_tracked(
            HookEvent::Create,
            &script,
            &context_for(&dir),
            payload,
            Duration::from_millis(200),
        );
        assert!(
            matches!(result, Err(BeforeHookError::Failed(_))),
            "{result:?}"
        );
        let writer = writer.expect("stdin writer");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = writer.join();
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "stdin writer still blocked: the hook's child survived the timeout"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn timed_out_hook_takes_its_background_jobs() {
        let dir = test_dir("timeout-group");
        let script = write_test_script(&dir, "sleep 30 &\necho $! > pid\nwait");
        // The deadline can fire before a loaded machine (parallel tests, a
        // git hook under lazygit) gets the shell far enough to start its job
        // and record the pid. There's nothing to check then: retry with
        // more time instead of failing.
        let pid = [300, 1_000, 5_000]
            .into_iter()
            .find_map(|ms| {
                let limit = Duration::from_millis(ms);
                let report =
                    run_with_timeout(HookEvent::Update, &script, &context_for(&dir), limit);
                assert_eq!(report.execution, HookExecution::TimedOut(limit));
                std::fs::read_to_string(dir.join("pid"))
                    .ok()
                    .filter(|pid| !pid.trim().is_empty())
            })
            .expect("hook never started its background job");
        let pid = pid.trim();
        let alive = || {
            Command::new("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(), "background job {pid} outlived the killed hook");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
