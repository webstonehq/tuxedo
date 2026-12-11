//! ANSI highlighting for the CLI's text listings, modelled on todo.txt-cli.
//!
//! Lines are colored by priority (or dimmed when done), with `+project`,
//! `@context`, dates, `key:value` metadata, and overdue / due-today `due:`
//! tokens highlighted inside them. A timed `due:YYYY-MM-DDTHH:MM` counts as
//! overdue once its time has passed today, as in the TUI. The same environment variables todo.sh
//! reads (`PRI_A`…`PRI_Z`, `PRI_X`, `COLOR_DONE`, `COLOR_PROJECT`,
//! `COLOR_CONTEXT`, `COLOR_DATE`, `COLOR_NUMBER`, `COLOR_META`) override the
//! defaults; values use todo.sh's `\033[…m` notation, and an empty value turns
//! that highlight off.

use crate::link;
use crate::todo::{Task, split_due, starts_with_iso_date};

const RESET: &str = "\x1b[0m";
const OVERDUE: &str = "\x1b[1;31m";
const DUE_TODAY: &str = "\x1b[1;33m";

/// Decide whether listings are colored. Precedence: the `-c`/`-p` flags
/// (`flag`), then `TODOTXT_PLAIN` (`1` plain, `0` color — todo.sh's switch),
/// then `NO_COLOR` (set and non-empty disables), then whether stdout is a
/// terminal.
pub(super) fn enabled(
    flag: Option<bool>,
    todotxt_plain: Option<&str>,
    no_color: bool,
    tty: bool,
) -> bool {
    if let Some(color) = flag {
        return color;
    }
    match todotxt_plain {
        Some("1") => false,
        Some("0") => true,
        _ => !no_color && tty,
    }
}

/// Resolved escape sequences. Empty strings mean "no highlight".
pub(super) struct Palette {
    pri: [String; 26],
    done: String,
    project: String,
    context: String,
    date: String,
    number: String,
    meta: String,
    /// Local wall-clock time (`HH:MM`) a timed `due:` today is compared to.
    now: String,
}

impl Palette {
    pub(super) fn from_env() -> Self {
        Self {
            now: chrono::Local::now().format("%H:%M").to_string(),
            ..Self::from_lookup(|k| std::env::var(k).ok())
        }
    }

    /// Build from an env lookup; unset keys fall back to the defaults.
    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let var = |key: &str, default: &str| match get(key) {
            Some(v) => decode(&v),
            None => default.to_string(),
        };
        let pri_x = var("PRI_X", "\x1b[1;37m");
        let pri = std::array::from_fn(|i| {
            let letter = (b'A' + i as u8) as char;
            let default = match letter {
                'A' => "\x1b[1;33m",
                'B' => "\x1b[0;32m",
                'C' => "\x1b[1;34m",
                _ => pri_x.as_str(),
            };
            var(&format!("PRI_{letter}"), default)
        });
        Self {
            pri,
            done: var("COLOR_DONE", "\x1b[2m"),
            project: var("COLOR_PROJECT", "\x1b[0;36m"),
            context: var("COLOR_CONTEXT", "\x1b[0;35m"),
            date: var("COLOR_DATE", ""),
            number: var("COLOR_NUMBER", "\x1b[2m"),
            meta: var("COLOR_META", "\x1b[2m"),
            now: String::new(),
        }
    }

    /// Render one numbered row (`{n:>width} {raw}`) with escapes. Stripping
    /// the escapes yields exactly the plain row.
    pub(super) fn row(&self, n: usize, width: usize, task: &Task, today: &str) -> String {
        let mut out = String::with_capacity(task.raw.len() + 64);
        let num = format!("{n:>width$}");
        paint(&mut out, &self.number, &num, "");
        out.push(' ');
        let line = if task.done {
            self.done.as_str()
        } else {
            match task.priority {
                Some(c) if c.is_ascii_uppercase() => &self.pri[(c as u8 - b'A') as usize],
                _ => "",
            }
        };
        out.push_str(line);
        // Control characters (a captured ESC sequence, a stray CR) must not
        // reach the terminal.
        for (i, token) in crate::todo::single_line(&task.raw).split(' ').enumerate() {
            if i > 0 {
                out.push(' ');
            }
            // Done lines stay uniformly dim, like the TUI.
            let color = if task.done {
                ""
            } else {
                self.token_color(token, today)
            };
            paint(&mut out, color, token, line);
        }
        if !line.is_empty() {
            out.push_str(RESET);
        }
        out
    }

    /// A `+project` / `@context` name for `listproj` / `listcon`.
    pub(super) fn tag(&self, sigil: char, name: &str) -> String {
        let color = if sigil == '+' {
            &self.project
        } else {
            &self.context
        };
        let mut out = String::new();
        paint(
            &mut out,
            color,
            &crate::todo::single_line(&format!("{sigil}{name}")),
            "",
        );
        out
    }

    fn token_color(&self, token: &str, today: &str) -> &str {
        if token.len() > 1 && token.starts_with('+') {
            return &self.project;
        }
        if token.len() > 1 && token.starts_with('@') {
            return &self.context;
        }
        if let Some(due) = token.strip_prefix("due:")
            && let (date, time) = split_due(due)
            && is_date(date)
            && today.len() == 10
        {
            return match date.cmp(today) {
                std::cmp::Ordering::Less => OVERDUE,
                std::cmp::Ordering::Equal if time.is_some_and(|t| self.now.as_str() > t) => OVERDUE,
                std::cmp::Ordering::Equal => DUE_TODAY,
                std::cmp::Ordering::Greater => &self.meta,
            };
        }
        if is_date(token) {
            return &self.date;
        }
        if is_meta(token) {
            return &self.meta;
        }
        ""
    }
}

/// Push `text` wrapped in `color`, then restore the enclosing `line` color.
fn paint(out: &mut String, color: &str, text: &str, line: &str) {
    if color.is_empty() {
        out.push_str(text);
        return;
    }
    out.push_str(color);
    out.push_str(text);
    out.push_str(RESET);
    out.push_str(line);
}

fn is_date(s: &str) -> bool {
    s.len() == 10 && starts_with_iso_date(s)
}

/// `key:value` with a lowercase key, as the TUI styles metadata. URLs are
/// excluded so `https:` isn't treated as a key.
fn is_meta(token: &str) -> bool {
    if link::is_url(token) {
        return false;
    }
    let Some((k, v)) = token.split_once(':') else {
        return false;
    };
    !v.is_empty()
        && k.starts_with(|c: char| c.is_ascii_lowercase())
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Translate todo.sh's color notation (`\033[1;33m`, any number of
/// backslashes, or `\e`) into real escape characters.
fn decode(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut rest = v;
    while let Some(pos) = rest.find('\\') {
        out.push_str(&rest[..pos]);
        let after = rest[pos..].trim_start_matches('\\');
        if let Some(tail) = after.strip_prefix("033") {
            out.push('\x1b');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix('e') {
            out.push('\x1b');
            rest = tail;
        } else {
            out.push_str(&rest[pos..rest.len() - after.len()]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::todo::parse_line;

    fn defaults() -> Palette {
        Palette::from_lookup(|_| None)
    }

    fn strip(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn enabled_precedence() {
        // Not a terminal → plain; a terminal → color.
        assert!(!enabled(None, None, false, false));
        assert!(enabled(None, None, false, true));
        // NO_COLOR and TODOTXT_PLAIN=1 disable on a terminal.
        assert!(!enabled(None, None, true, true));
        assert!(!enabled(None, Some("1"), false, true));
        // TODOTXT_PLAIN=0 forces color even when piped or with NO_COLOR.
        assert!(enabled(None, Some("0"), true, false));
        // Flags beat the environment.
        assert!(!enabled(Some(false), Some("0"), false, true));
        assert!(enabled(Some(true), Some("1"), true, false));
    }

    #[test]
    fn priority_line_with_tags_renders_expected_escapes() {
        let t = parse_line("(A) call mom +family @phone").unwrap();
        let row = defaults().row(3, 2, &t, "2026-05-06");
        assert_eq!(
            row,
            "\x1b[2m 3\x1b[0m \x1b[1;33m(A) call mom \
             \x1b[0;36m+family\x1b[0m\x1b[1;33m \
             \x1b[0;35m@phone\x1b[0m\x1b[1;33m\x1b[0m"
        );
    }

    #[test]
    fn done_line_is_dimmed_without_token_highlights() {
        let t = parse_line("x 2026-05-01 paid +bills").unwrap();
        let row = defaults().row(1, 1, &t, "2026-05-06");
        assert_eq!(
            row,
            "\x1b[2m1\x1b[0m \x1b[2mx 2026-05-01 paid +bills\x1b[0m"
        );
    }

    #[test]
    fn due_tokens_flag_overdue_and_today() {
        let p = defaults();
        let today = "2026-05-06";
        let row = p.row(1, 1, &parse_line("a due:2026-05-01").unwrap(), today);
        assert!(row.contains("\x1b[1;31mdue:2026-05-01\x1b[0m"));
        let row = p.row(1, 1, &parse_line("a due:2026-05-06").unwrap(), today);
        assert!(row.contains("\x1b[1;33mdue:2026-05-06\x1b[0m"));
        let row = p.row(1, 1, &parse_line("a due:2026-06-01").unwrap(), today);
        assert!(row.contains("\x1b[2mdue:2026-06-01\x1b[0m"));
    }

    #[test]
    fn timed_due_today_turns_overdue_once_its_time_passes() {
        let p = Palette {
            now: "12:00".into(),
            ..defaults()
        };
        let today = "2026-05-06";
        let row = p.row(1, 1, &parse_line("a due:2026-05-06T09:30").unwrap(), today);
        assert!(
            row.contains("\x1b[1;31mdue:2026-05-06T09:30\x1b[0m"),
            "{row:?}"
        );
        let row = p.row(1, 1, &parse_line("a due:2026-05-06T18:00").unwrap(), today);
        assert!(
            row.contains("\x1b[1;33mdue:2026-05-06T18:00\x1b[0m"),
            "{row:?}"
        );
        let row = p.row(1, 1, &parse_line("a due:2026-05-05T18:00").unwrap(), today);
        assert!(
            row.contains("\x1b[1;31mdue:2026-05-05T18:00\x1b[0m"),
            "{row:?}"
        );
        let row = p.row(1, 1, &parse_line("a due:2026-06-01T08:00").unwrap(), today);
        assert!(
            row.contains("\x1b[2mdue:2026-06-01T08:00\x1b[0m"),
            "{row:?}"
        );
    }

    #[test]
    fn done_line_with_pri_tag_is_dimmed_not_priority_colored() {
        // `x` moves the priority into a `pri:` tag; the line stays done-dim
        // and the tag gets no priority or metadata color of its own.
        let t = parse_line("x 2026-05-06 2026-05-01 call mom +family pri:A").unwrap();
        let row = defaults().row(2, 1, &t, "2026-05-06");
        assert_eq!(
            row,
            "\x1b[2m2\x1b[0m \x1b[2mx 2026-05-06 2026-05-01 call mom +family pri:A\x1b[0m"
        );
    }

    #[test]
    fn stripping_escapes_yields_plain_row() {
        let p = defaults();
        for raw in [
            "(B) 2026-05-01 plan  trip +travel @home due:2026-05-01 https://x.y/z",
            "x 2026-05-02 done thing",
            "x 2026-05-06 2026-05-01 call mom pri:B due:2026-05-06T09:30",
            "(A) timed due:2026-05-06T09:30",
            "plain words only",
            "(Q) odd priority key:val",
        ] {
            let t = parse_line(raw).unwrap();
            assert_eq!(strip(&p.row(12, 3, &t, "2026-05-06")), format!(" 12 {raw}"));
        }
    }

    #[test]
    fn url_is_not_metadata() {
        assert!(!is_meta("https://example.com"));
        assert!(is_meta("rec:1w"));
        assert!(!is_meta("Note:x"));
        assert!(!is_meta("key:"));
    }

    #[test]
    fn env_overrides_use_todo_sh_notation() {
        let p = Palette::from_lookup(|k| match k {
            "PRI_A" => Some("\\\\033[0;31m".into()),
            "PRI_X" => Some("\\e[0;34m".into()),
            "COLOR_NUMBER" => Some(String::new()),
            _ => None,
        });
        let row = p.row(1, 1, &parse_line("(A) x").unwrap(), "");
        assert_eq!(row, "1 \x1b[0;31m(A) x\x1b[0m");
        // Unset letters inherit PRI_X.
        let row = p.row(1, 1, &parse_line("(D) y").unwrap(), "");
        assert_eq!(row, "1 \x1b[0;34m(D) y\x1b[0m");
    }

    #[test]
    fn tags_are_colored() {
        assert_eq!(defaults().tag('+', "work"), "\x1b[0;36m+work\x1b[0m");
        assert_eq!(defaults().tag('@', "home"), "\x1b[0;35m@home\x1b[0m");
    }
}
