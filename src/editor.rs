//! External editor integration shared by the TUI (`E`, `o`/`O`) and the CLI
//! (`tuxedo edit N`).
//!
//! The editor is `$VISUAL`, then `$EDITOR`. There is no hard-coded fallback:
//! when neither is set callers report that instead of guessing.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Message shown when neither `$VISUAL` nor `$EDITOR` is set.
pub const NO_EDITOR: &str = "no editor: set $VISUAL or $EDITOR";

/// Pick the editor command from `$VISUAL` / `$EDITOR` values. Blank values
/// count as unset. Takes the values as parameters so tests don't have to
/// mutate the process environment.
pub fn resolve_editor(visual: Option<&str>, editor: Option<&str>) -> Option<String> {
    [visual, editor]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|v| !v.is_empty())
        .map(str::to_string)
}

/// [`resolve_editor`] against the real environment.
pub fn editor_from_env() -> Option<String> {
    resolve_editor(
        std::env::var("VISUAL").ok().as_deref(),
        std::env::var("EDITOR").ok().as_deref(),
    )
}

/// Run `editor` on `path` and wait for it. See [`editor_command`] for how
/// the value becomes a program and arguments, so both `code --wait` and
/// `C:\Program Files\Notepad++\notepad++.exe` work. A non-zero exit (e.g.
/// vim's `:cq`) is an error: the caller must treat it as an abort.
pub fn run_editor(editor: &str, path: &Path) -> Result<()> {
    let (program, args) = editor_command(editor)?;
    let status = Command::new(program)
        .args(args)
        .arg(path)
        .status()
        .with_context(|| format!("failed to launch editor `{editor}`"))?;
    if !status.success() {
        bail!("editor exited with {status}; nothing changed");
    }
    Ok(())
}

/// Program and leading arguments for an `$EDITOR` value. A value naming an
/// existing file is the program as a whole, spaces and all. Otherwise it is
/// split into words: whitespace separates them, `'…'` is literal, `"…"`
/// keeps whitespace and honours `\"` and `\\`, and an unquoted `\` escapes
/// only whitespace, a quote or `\` (so `C:\bin\ed.exe` stays as written).
pub fn editor_command(editor: &str) -> Result<(String, Vec<String>)> {
    if Path::new(editor).is_file() {
        return Ok((editor.to_string(), Vec::new()));
    }
    let mut words = split_words(editor)?.into_iter();
    let Some(program) = words.next() else {
        bail!("{NO_EDITOR}");
    };
    Ok((program, words.collect()))
}

fn split_words(s: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => word.push(c),
                        None => bail!("unterminated ' in editor command `{s}`"),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next_if(|n| matches!(n, '"' | '\\')) {
                            Some(escaped) => word.push(escaped),
                            None => word.push('\\'),
                        },
                        Some(c) => word.push(c),
                        None => bail!("unterminated \" in editor command `{s}`"),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next_if(|n| n.is_whitespace() || matches!(n, '\'' | '"' | '\\')) {
                    Some(escaped) => word.push(escaped),
                    None => word.push('\\'),
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// Validate an editor result for a single task: after trimming surrounding
/// whitespace it must be exactly one non-empty line. Anything else would
/// write extra lines into todo.txt behind the store's back.
pub fn single_line(text: &str) -> Result<&str> {
    let line = text.trim();
    if line.is_empty() {
        bail!("task text cannot be empty; nothing changed");
    }
    if line.contains(['\n', '\r']) {
        bail!("task must stay on one line; nothing changed");
    }
    Ok(line)
}

/// Open `content` (one task line) in `editor` via a temp file. Returns
/// `Ok(None)` when the line came back unchanged, `Ok(Some(line))` with the
/// validated new line otherwise.
pub fn edit_task_line(editor: &str, content: &str) -> Result<Option<String>> {
    let tf = TempFile::create(content)?;
    run_editor(editor, &tf.path)?;
    let edited = std::fs::read_to_string(&tf.path)
        .with_context(|| format!("reading temp file {}", tf.path.display()))?;
    let line = single_line(&edited)?;
    if line == content.trim() {
        return Ok(None);
    }
    Ok(Some(line.to_string()))
}

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn create(content: &str) -> Result<Self> {
        use std::io::Write;
        // `*.todo.txt` so editors pick up todo.txt syntax highlighting.
        let (path, mut file) = create_private_temp("tuxedo-edit-", ".todo.txt")
            .context("creating temp file for the editor")?;
        // Owned from here on, so a failed write still removes the file.
        let tf = Self { path };
        file.write_all(format!("{content}\n").as_bytes())
            .with_context(|| format!("writing temp file {}", tf.path.display()))?;
        Ok(tf)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Create a fresh file `<prefix><pid>-<random><suffix>` in the temp dir,
/// readable and writable only by the owner on Unix. `create_new` never
/// follows or reuses something already at the path (a planted symlink or
/// file); the random part makes the name unguessable, and a collision just
/// picks another name.
pub(crate) fn create_private_temp(
    prefix: &str,
    suffix: &str,
) -> std::io::Result<(PathBuf, std::fs::File)> {
    let dir = std::env::temp_dir();
    let mut attempts = 0;
    loop {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes)
            .map_err(|e| std::io::Error::other(format!("getrandom: {e}")))?;
        let path = dir.join(format!(
            "{prefix}{}-{:016x}{suffix}",
            std::process::id(),
            u64::from_le_bytes(bytes)
        ));
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 16 => {
                attempts += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visual_wins_over_editor() {
        assert_eq!(
            resolve_editor(Some("code -w"), Some("vim")).as_deref(),
            Some("code -w")
        );
    }

    #[test]
    fn blank_visual_falls_through_to_trimmed_editor() {
        assert_eq!(
            resolve_editor(Some("   "), Some("  nano  ")).as_deref(),
            Some("nano")
        );
    }

    #[test]
    fn neither_set_resolves_to_none() {
        assert_eq!(resolve_editor(None, None), None);
        assert_eq!(resolve_editor(Some(""), Some(" ")), None);
    }

    #[test]
    fn single_line_accepts_trailing_newline() {
        assert_eq!(
            single_line("(A) call mom\n").unwrap_or_default(),
            "(A) call mom"
        );
    }

    #[test]
    fn single_line_rejects_multiple_lines() {
        assert!(single_line("first\nsecond\n").is_err());
        assert!(single_line("first\r\nsecond").is_err());
    }

    #[test]
    fn single_line_rejects_empty() {
        assert!(single_line("\n  \n").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn nonzero_exit_aborts() {
        assert!(edit_task_line("false", "task").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unchanged_line_is_none() {
        assert_eq!(edit_task_line("true", "task").ok().flatten(), None);
    }

    #[test]
    fn missing_program_is_error() {
        assert!(edit_task_line("tuxedo-no-such-editor-xyz", "task").is_err());
    }

    fn words(s: &str) -> Vec<String> {
        split_words(s).expect("splits")
    }

    #[test]
    fn editor_value_splits_with_quotes() {
        assert_eq!(words("code --wait"), ["code", "--wait"]);
        assert_eq!(
            words("\"/Applications/My Editor/bin/ed\" -w"),
            ["/Applications/My Editor/bin/ed", "-w"]
        );
        assert_eq!(words("'a b' c\\ d \"x\\\"y\""), ["a b", "c d", "x\"y"]);
        assert_eq!(words("C:\\bin\\ed.exe /x"), ["C:\\bin\\ed.exe", "/x"]);
        assert_eq!(words("ed ''"), ["ed", ""]);
        assert!(split_words("ed 'open").is_err());
        assert!(split_words("ed \"open").is_err());
        assert!(editor_command("  ").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn editor_path_with_spaces_runs_as_one_program() {
        let dir = crate::hooks::test_dir("editor space");
        let program = dir.join("my editor");
        crate::hooks::write_executable(
            &program,
            "#!/bin/sh\necho \"$1\" > \"$(dirname \"$0\")/path\"\necho edited > \"$1\"\n",
        );
        let editor = program.to_str().expect("utf-8 path");
        assert_eq!(
            edit_task_line(editor, "task").expect("editor runs"),
            Some("edited".to_string())
        );
        let used = std::fs::read_to_string(dir.join("path")).expect("path recorded");
        let used = Path::new(used.trim());
        assert!(used.to_string_lossy().ends_with(".todo.txt"));
        assert!(!used.exists(), "temp file is removed after editing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn private_temp_is_owner_only_and_never_reused() {
        use std::os::unix::fs::PermissionsExt;
        let (a, _fa) = create_private_temp("tuxedo-test-", ".todo.txt").expect("create a");
        let (b, _fb) = create_private_temp("tuxedo-test-", ".todo.txt").expect("create b");
        assert_ne!(a, b);
        let mode = std::fs::metadata(&a).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }
}
