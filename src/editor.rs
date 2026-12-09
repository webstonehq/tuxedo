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

/// Run `editor` on `path` and wait for it. The command is split on
/// whitespace so values like `code --wait` work. A non-zero exit (e.g. vim's
/// `:cq`) is an error: the caller must treat it as an abort.
pub fn run_editor(editor: &str, path: &Path) -> Result<()> {
    let mut parts = editor.split_whitespace();
    let Some(program) = parts.next() else {
        bail!("{NO_EDITOR}");
    };
    let status = Command::new(program)
        .args(parts)
        .arg(path)
        .status()
        .with_context(|| format!("failed to launch editor `{editor}`"))?;
    if !status.success() {
        bail!("editor exited with {status}; nothing changed");
    }
    Ok(())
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
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        // `*.todo.txt` so editors pick up todo.txt syntax highlighting.
        let path = std::env::temp_dir().join(format!(
            "tuxedo-edit-{}-{nanos}.todo.txt",
            std::process::id()
        ));
        std::fs::write(&path, format!("{content}\n"))
            .with_context(|| format!("writing temp file {}", path.display()))?;
        Ok(Self { path })
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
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
}
