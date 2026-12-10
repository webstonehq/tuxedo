use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tuxedo-cli-color-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create fixture directory");
    std::fs::write(
        dir.join("todo.txt"),
        "(A) call mom +family @phone\nx 2026-05-01 paid rent\n",
    )
    .expect("seed todo file");
    dir
}

/// Run `tuxedo` with stdout piped (never a terminal) and a clean color env.
/// `HOME`, `XDG_*`, and an empty `TODO_ACTIONS_DIR` keep the developer's
/// config and add-ons (e.g. a local `ls` add-on) out of the result.
fn run(args: &[&str], env: &[(&str, &str)]) -> String {
    let dir = fixture();
    std::fs::create_dir_all(dir.join("actions")).expect("create actions dir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tuxedo"));
    cmd.args(args)
        .current_dir(&dir)
        .env("TODO_FILE", dir.join("todo.txt"))
        .env("DONE_FILE", dir.join("done.txt"))
        .env("HOME", dir.join("home"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("TODO_ACTIONS_DIR", dir.join("actions"))
        .env("TUXEDO_NO_UPDATE_CHECK", "1")
        .env_remove("TODOTXT_PLAIN")
        .env_remove("NO_COLOR");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run tuxedo");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(0));
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

const PLAIN_LS: &str =
    "1 (A) call mom +family @phone\n2 x 2026-05-01 paid rent\n--\nTODO: 2 of 2 tasks shown\n";

#[test]
fn piped_output_is_plain() {
    assert_eq!(run(&["ls"], &[]), PLAIN_LS);
}

#[test]
fn forced_color_highlights_rows_but_not_footer() {
    let out = run(&["-c", "ls"], &[]);
    assert!(out.starts_with(
        "\x1b[2m1\x1b[0m \x1b[1;33m(A) call mom \x1b[0;36m+family\x1b[0m\x1b[1;33m \
         \x1b[0;35m@phone\x1b[0m\x1b[1;33m\x1b[0m\n"
    ));
    assert!(out.ends_with("--\nTODO: 2 of 2 tasks shown\n"));
    assert_eq!(run(&["ls"], &[("TODOTXT_PLAIN", "0")]), out);
}

#[test]
fn plain_switches_disable_forced_color() {
    assert_eq!(run(&["-c", "-p", "ls"], &[]), PLAIN_LS);
    assert_eq!(run(&["--plain", "ls"], &[("TODOTXT_PLAIN", "0")]), PLAIN_LS);
    assert_eq!(run(&["ls"], &[("TODOTXT_PLAIN", "1")]), PLAIN_LS);
    assert_eq!(run(&["ls"], &[("NO_COLOR", "1")]), PLAIN_LS);
}

#[test]
fn json_is_never_colored() {
    assert!(!run(&["-c", "--json", "ls"], &[]).contains('\x1b'));
}

#[test]
fn color_flags_combine_with_search_up_and_json() {
    let colored = run(&["-c", "ls"], &[]);
    assert_eq!(run(&["--search-up", "-c", "ls"], &[]), colored);
    assert_eq!(run(&["-c", "--search-up", "ls"], &[]), colored);
    assert_eq!(
        run(&["--search-up", "-p", "ls"], &[("TODOTXT_PLAIN", "0")]),
        PLAIN_LS
    );
    let json = run(&["--search-up", "-c", "--json", "ls"], &[]);
    assert!(!json.contains('\x1b'), "{json}");
    assert_eq!(run(&["--json", "--search-up", "ls"], &[]), json);
}
