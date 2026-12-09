//! Persisted configuration, defaulting to
//! `${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/config.toml`.
//!
//! Uses simple `key = value` lines; comments, blank lines and unknown keys are
//! ignored. Load failures use defaults; save methods return I/O errors.
//! Explicit-path methods let callers use another destination.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::app::WeekStart;
use crate::app::{Density, GroupBy, Sort};
use crate::hooks::HookConfig;

/// Archive (done.txt) tags offered by autocomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveAutocomplete {
    /// Every project and context in done.txt.
    All,
    /// Only these sigil-prefixed tags (`+proj`, `@ctx`).
    Tags(Vec<String>),
}

impl ArchiveAutocomplete {
    /// `true`/`false` (and the other `parse_bool` spellings) or a
    /// comma-separated list of `+project` / `@context` tags. Entries without
    /// a sigil are ignored; an empty list means off.
    fn parse(v: &str) -> Option<Self> {
        if let Some(b) = parse_bool(v) {
            return b.then_some(Self::All);
        }
        let tags: Vec<String> = v
            .split(',')
            .map(str::trim)
            .filter(|t| t.len() > 1 && (t.starts_with('+') || t.starts_with('@')))
            .map(str::to_string)
            .collect();
        (!tags.is_empty()).then_some(Self::Tags(tags))
    }

    /// Whether the archive tag `name` (without sigil) of kind `sigil`
    /// (`'+'` or `'@'`) should be offered.
    pub fn includes(&self, sigil: char, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Tags(tags) => tags
                .iter()
                .any(|t| t.strip_prefix(sigil).is_some_and(|n| n == name)),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Config {
    pub hooks: HookConfig,
    pub theme: Option<String>,
    pub density: Option<Density>,
    pub sort: Option<Sort>,
    /// List grouping (`auto`, `none`, `priority`, `due`); `auto` follows sort.
    pub group_by: Option<GroupBy>,
    pub show_left: Option<bool>,
    pub show_right: Option<bool>,
    pub show_line_num: Option<bool>,
    pub show_task_count: Option<bool>,
    pub show_status_bar: Option<bool>,
    pub show_done: Option<bool>,
    pub show_future: Option<bool>,
    pub show_blocked: Option<bool>,
    /// 64-character lowercase-hex token gating the in-TUI capture server.
    /// Persisted across sessions so phone bookmarks survive a relaunch.
    /// Stored on disk; only meaningful for LAN access, but flagged here
    /// so readers can decide whether to scrub it from shared dotfiles.
    pub share_token: Option<String>,
    /// Port the capture server binds to on first `s` press. Persisted
    /// so the same QR survives across sessions. If the port is taken on
    /// a future launch, the server falls back to an OS-assigned port
    /// and rewrites this field.
    pub share_port: Option<u16>,
    /// User-defined saved searches, as `(name, query)` pairs in file
    /// order. Serialized one-per-line as `filter.<name> = <query>`.
    /// The query is a `/`-search needle (subsequence match on the task
    /// body); see `App::save_current_filter_as`.
    pub filters: Vec<(String, String)>,
    /// Directory used by note actions for relative `note:<path>` tokens and
    /// generated task notes. Serialized as `notes_dir = "~/notes"`.
    pub notes_dir: Option<String>,
    /// Metadata keys whose `key:value` tokens are omitted from rendered
    /// task rows (list + archive). The line is stored on disk untouched;
    /// this only affects display. Serialized as `hide_keys = a, b, c`.
    pub hidden_keys: Vec<String>,
    /// Which done.txt projects/contexts feed `+`/`@` autocomplete. `None`
    /// (the default) offers only todo.txt tags. Serialized as
    /// `include_in_autocomplete = true` or `= +proj, @ctx`.
    pub include_in_autocomplete: Option<ArchiveAutocomplete>,
    pub week_start: Option<WeekStart>,
    /// Whether typing `rec:` (or picking `/rec`) inside the create/edit
    /// dialog opens the recurrence builder overlay. `false` keeps the
    /// dialog a single plain text field — `rec:` is typed by hand. Defaults
    /// to `true`. Serialized as `recurrence_builder = false`.
    pub recurrence_builder: Option<bool>,
    /// URL templates for `Ctrl-O`, as `(key, template)` pairs in file
    /// order. Serialized one-per-line as `link.<key> = <template>`; a
    /// `<key>:<value>` tag on a task opens the template with `{}` replaced
    /// by the value. See `crate::link`.
    pub link_templates: Vec<(String, String)>,
    /// Whether the TUI captures the mouse (click to select, wheel to
    /// scroll, click filters). `false` leaves the terminal's native
    /// clicking and text selection alone. Defaults to `true`. Serialized as
    /// `mouse = false`.
    pub mouse: Option<bool>,
    /// Priority letters the `p` key cycles through, in order. Parsed as a
    /// comma-separated list of single A-Z letters, uppercased, duplicates
    /// dropped so the cycle position stays unambiguous. Empty means unset;
    /// `Prefs` falls back to `A`, `B`, `C`. Serialized as
    /// `priorities = A, B, C`.
    pub priorities: Vec<char>,
    /// chrono strftime pattern used to display dates (due, created,
    /// archive headers). Display-only: todo.txt stays ISO. `None` keeps
    /// the ISO `%Y-%m-%d` default. An invalid pattern is kept here so it
    /// round-trips, but `Prefs` falls back to ISO and reports it (see
    /// [`validate_date_format`]). Serialized as `date_format = "%d.%m.%Y"`.
    pub date_format: Option<String>,
}

/// The ISO display format used when `date_format` is unset or invalid.
pub const DEFAULT_DATE_FORMAT: &str = "%Y-%m-%d";

/// Check that `fmt` can format a calendar date. Rejects unknown specifiers
/// (chrono `Item::Error`) and time-only fields like `%H`, both of which
/// would make chrono's `Display` fail (and `to_string` panic) at render.
pub fn validate_date_format(fmt: &str) -> Result<(), String> {
    use chrono::format::{Item, StrftimeItems};
    if StrftimeItems::new(fmt).any(|i| matches!(i, Item::Error)) {
        return Err(format!("invalid date_format {fmt:?}"));
    }
    let sample = chrono::NaiveDate::from_ymd_opt(2026, 1, 31).expect("valid date");
    let mut out = String::new();
    write!(out, "{}", sample.format(fmt))
        .map_err(|_| format!("date_format {fmt:?} needs a time, not just a date"))
}

/// Render an ISO `YYYY-MM-DD` date with `fmt` (already validated). `None`,
/// or a value that isn't an ISO date, is returned unchanged.
pub fn display_date<'a>(iso: &'a str, fmt: Option<&str>) -> Cow<'a, str> {
    let Some(fmt) = fmt else {
        return Cow::Borrowed(iso);
    };
    match chrono::NaiveDate::parse_from_str(iso, DEFAULT_DATE_FORMAT) {
        Ok(d) => Cow::Owned(d.format(fmt).to_string()),
        Err(_) => Cow::Borrowed(iso),
    }
}

impl Config {
    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn save(&self) -> io::Result<()> {
        let path =
            Self::path().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no config dir"))?;
        self.save_to(&path)
    }

    /// Read a config file from an explicit path. Missing or unreadable files
    /// fall back to defaults so callers don't need to distinguish first-run
    /// from corrupt files.
    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(s) => parse(&s),
            Err(_) => Self::default(),
        }
    }

    /// Write a config file to an explicit path. Writes directly through a
    /// symlink when the path is one (preserving the link), otherwise uses
    /// atomic tmp-then-rename so concurrent writers don't clobber each other.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let body = serialize(self);
        if path.is_symlink() {
            // Write directly through the symlink to preserve it.
            return fs::write(path, body);
        }
        // Atomic write: tmp-then-rename.
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let stem = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "config".to_string());
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{stem}.tmp.{}.{}", std::process::id(), n);
        let tmp = path
            .parent()
            .map(|p| p.join(&tmp_name))
            .unwrap_or_else(|| PathBuf::from(&tmp_name));
        fs::write(&tmp, body)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Resolve `${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/config.toml`.
    /// Returns None only when neither XDG_CONFIG_HOME nor HOME is set.
    pub fn path() -> Option<PathBuf> {
        let base = crate::xdg::config_home()?;
        Some(Self::path_in(&base))
    }

    /// Load config from an explicit path, returning an error on read or parse
    /// failure instead of silently defaulting. Used by the hot-reload watcher
    /// so a corrupt file at runtime doesn't reset prefs to defaults.
    pub fn load_strict(path: &Path) -> Result<Self, String> {
        let s = fs::read_to_string(path).map_err(|e| format!("cannot read config: {e}"))?;
        Ok(parse(&s))
    }

    /// Construct the config path under an explicit XDG-style base directory.
    /// Used by tests to avoid mutating process env.
    pub fn path_in(xdg_base: &Path) -> PathBuf {
        xdg_base.join("tuxedo").join("config.toml")
    }
}

fn parse(s: &str) -> Config {
    let mut c = Config::default();
    for line in s.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = unquote(v.trim());
        let v: &str = &v;
        match k {
            "hook.after_mutation" => {
                c.hooks.after_mutation = (!v.trim().is_empty()).then(|| PathBuf::from(v));
            }
            "theme" => c.theme = Some(v.to_string()),
            "density" => c.density = v.parse().ok(),
            "sort" => c.sort = v.parse().ok(),
            "group_by" => c.group_by = v.parse().ok(),
            "show_left" => c.show_left = parse_bool(v),
            "show_right" => c.show_right = parse_bool(v),
            "show_line_num" => c.show_line_num = parse_bool(v),
            "show_task_count" => c.show_task_count = parse_bool(v),
            "show_status_bar" => c.show_status_bar = parse_bool(v),
            "show_done" => c.show_done = parse_bool(v),
            "show_future" => c.show_future = parse_bool(v),
            "show_blocked" => c.show_blocked = parse_bool(v),
            // Reject anything that isn't a valid hex token so we don't
            // carry forward a corrupt value that the server would later
            // refuse to compare against.
            "share_token" if v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit()) => {
                c.share_token = Some(v.to_ascii_lowercase());
            }
            "share_port" => c.share_port = v.parse().ok(),
            "notes_dir" if !v.trim().is_empty() => c.notes_dir = Some(v.to_string()),
            // Comma-separated key list; surrounding whitespace trimmed and
            // empty entries (trailing/double comma) dropped so a hand-
            // edited line is forgiving.
            "hide_keys" => {
                c.hidden_keys = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            // Same forgiving comma split as `hide_keys`. Anything that is
            // not a single ASCII letter is dropped rather than failing the
            // whole file, matching this parser's forward-compatible habit.
            "priorities" => c.priorities = parse_priorities(v),
            "week_start" => c.week_start = v.parse().ok(),
            "recurrence_builder" => c.recurrence_builder = parse_bool(v),
            "mouse" => c.mouse = parse_bool(v),
            "date_format" => c.date_format = (!v.is_empty()).then(|| v.to_string()),
            "include_in_autocomplete" => {
                c.include_in_autocomplete = ArchiveAutocomplete::parse(v);
            }
            // Saved searches: `filter.<name> = <query>`. The name is the
            // (trimmed) text after the `filter.` prefix; the query is the
            // (unquoted) value, which may itself contain `=`. A repeated
            // name collapses to one entry, last value wins, position of
            // the first occurrence kept — matching `upsert`'s semantics.
            _ if k
                .strip_prefix("filter.")
                .is_some_and(|n| !n.trim().is_empty()) =>
            {
                let name = k.strip_prefix("filter.").expect("checked above").trim();
                upsert(&mut c.filters, name, v);
            }
            // Link templates: `link.<key> = <url with {}>`, same name and
            // repeat rules as `filter.`. A template without `{}` can't carry
            // the tag's value, so it's dropped like any other invalid value.
            _ if k
                .strip_prefix("link.")
                .is_some_and(|n| !n.trim().is_empty())
                && v.contains(crate::link::PLACEHOLDER) =>
            {
                let key = k.strip_prefix("link.").expect("checked above").trim();
                upsert(&mut c.link_templates, key, v);
            }
            _ => {} // forward-compatible: ignore unknowns
        }
    }
    c
}

/// Replace the value for `name` in place, or append a new pair.
fn upsert(pairs: &mut Vec<(String, String)>, name: &str, value: &str) {
    match pairs.iter_mut().find(|(n, _)| n.as_str() == name) {
        Some((_, v)) => *v = value.to_string(),
        None => pairs.push((name.to_string(), value.to_string())),
    }
}

/// String values are written as quoted, escaped TOML basic strings (see
/// [`quote`]); booleans and numbers stay bare.
fn serialize(c: &Config) -> String {
    let mut out = String::from("# tuxedo config\n");
    // writeln! against a String is infallible; the unwrap can never fire.
    if let Some(v) = &c.hooks.after_mutation {
        let _ = writeln!(out, "hook.after_mutation = {}", quote(&v.to_string_lossy()));
    }
    if let Some(v) = &c.theme {
        let _ = writeln!(out, "theme = {}", quote(v));
    }
    if let Some(v) = c.density {
        let _ = writeln!(out, "density = {}", quote(&v.to_string()));
    }
    if let Some(v) = c.sort {
        let _ = writeln!(out, "sort = {}", quote(&v.to_string()));
    }
    if let Some(v) = c.group_by {
        let _ = writeln!(out, "group_by = {}", quote(&v.to_string()));
    }
    if let Some(v) = c.show_left {
        let _ = writeln!(out, "show_left = {v}");
    }
    if let Some(v) = c.show_right {
        let _ = writeln!(out, "show_right = {v}");
    }
    if let Some(v) = c.show_line_num {
        let _ = writeln!(out, "show_line_num = {v}");
    }
    if let Some(v) = c.show_task_count {
        let _ = writeln!(out, "show_task_count = {v}");
    }
    if let Some(v) = c.show_status_bar {
        let _ = writeln!(out, "show_status_bar = {v}");
    }
    if let Some(v) = c.show_done {
        let _ = writeln!(out, "show_done = {v}");
    }
    if let Some(v) = c.show_future {
        let _ = writeln!(out, "show_future = {v}");
    }
    if let Some(v) = c.show_blocked {
        let _ = writeln!(out, "show_blocked = {v}");
    }
    if let Some(v) = &c.share_token {
        let _ = writeln!(out, "share_token = {}", quote(v));
    }
    if let Some(v) = c.share_port {
        let _ = writeln!(out, "share_port = {v}");
    }
    for (name, query) in &c.filters {
        let _ = writeln!(out, "filter.{name} = {}", quote(query));
    }
    for (key, template) in &c.link_templates {
        let _ = writeln!(out, "link.{key} = {}", quote(template));
    }
    if let Some(v) = &c.notes_dir {
        let _ = writeln!(out, "notes_dir = {}", quote(v));
    }
    if !c.hidden_keys.is_empty() {
        let _ = writeln!(out, "hide_keys = {}", quote(&c.hidden_keys.join(", ")));
    }
    if !c.priorities.is_empty() {
        let joined: Vec<String> = c.priorities.iter().map(char::to_string).collect();
        let _ = writeln!(out, "priorities = {}", quote(&joined.join(", ")));
    }
    if let Some(v) = c.week_start {
        let _ = writeln!(out, "week_start = {}", quote(&v.to_string()));
    }
    if let Some(v) = c.recurrence_builder {
        let _ = writeln!(out, "recurrence_builder = {v}");
    }
    if let Some(v) = c.mouse {
        let _ = writeln!(out, "mouse = {v}");
    }
    if let Some(v) = &c.date_format {
        let _ = writeln!(out, "date_format = {}", quote(v));
    }
    match &c.include_in_autocomplete {
        None => {}
        Some(ArchiveAutocomplete::All) => {
            let _ = writeln!(out, "include_in_autocomplete = true");
        }
        Some(ArchiveAutocomplete::Tags(tags)) => {
            let _ = writeln!(out, "include_in_autocomplete = {}", quote(&tags.join(", ")));
        }
    }
    out
}

/// Render `s` as a TOML basic string: wrapped in `"`, with `\` and `"`
/// escaped.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        if matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Accepts `A, B, C` and the TOML-array form `["A", "B", "C"]`.
fn parse_priorities(v: &str) -> Vec<char> {
    let v = v.trim();
    let v = v
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(v);
    let mut out: Vec<char> = Vec::new();
    for entry in v.split(',') {
        let entry = entry.trim();
        let entry = ['"', '\'']
            .iter()
            .find_map(|&q| entry.strip_prefix(q)?.strip_suffix(q))
            .unwrap_or(entry);
        let mut chars = entry.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            continue;
        };
        if !ch.is_ascii_alphabetic() {
            continue;
        }
        let ch = ch.to_ascii_uppercase();
        if !out.contains(&ch) {
            out.push(ch);
        }
    }
    out
}

/// Strip surrounding `"` and undo [`quote`]'s `\\` / `\"` escapes.
/// Unquoted values (older configs) are returned verbatim, so a bare
/// `C:\notes` keeps its backslash. Other escapes inside quotes are kept
/// as-is.
fn unquote(s: &str) -> Cow<'_, str> {
    let b = s.as_bytes();
    if !(b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"') {
        return Cow::Borrowed(s);
    }
    let inner = &s[1..s.len() - 1];
    if !inner.contains('\\') {
        return Cow::Borrowed(inner);
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' && matches!(chars.peek(), Some('\\' | '"')) {
            out.push(chars.next().expect("peeked"));
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Parse a string "boolean" into an actual boolean
/// **"true"|"on"|"yes"|"1"** => `true`
/// **"false"|"off"|"no"|"0"** => `false`
/// else => None
fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_key_parses_and_defaults_to_capture_on() {
        assert_eq!(parse("mouse = false\n").mouse, Some(false));
        assert_eq!(parse("").mouse, None);
        assert!(crate::app::Prefs::from_config(Config::default()).mouse);
        assert!(!crate::app::Prefs::from_config(parse("mouse = false\n")).mouse);
    }

    #[test]
    fn round_trips() {
        let c = Config {
            hooks: HookConfig {
                after_mutation: Some("/opt/tuxedo/hooks/mutation".into()),
            },
            theme: Some("Nord".into()),
            density: Some(Density::Cozy),
            sort: Some(Sort::Due),
            group_by: Some(GroupBy::Priority),
            show_left: Some(false),
            show_right: Some(true),
            show_line_num: Some(false),
            show_task_count: Some(true),
            show_status_bar: Some(true),
            show_done: Some(true),
            show_future: Some(true),
            show_blocked: Some(true),
            share_token: Some("a".repeat(64)),
            share_port: Some(18080),
            filters: vec![
                ("weekly".into(), "report".into()),
                ("waiting".into(), "@waiting due=2026".into()),
            ],
            notes_dir: Some("~/notes".into()),
            hidden_keys: vec!["uid".into(), "sync".into()],
            include_in_autocomplete: Some(ArchiveAutocomplete::Tags(vec![
                "+proj".into(),
                "@ctx".into(),
            ])),
            week_start: Some(WeekStart::Sunday),
            recurrence_builder: Some(false),
            link_templates: vec![("github".into(), "https://github.com/o/r/issues/{}".into())],
            mouse: Some(false),
            priorities: vec!['A', 'C', 'E'],
            date_format: Some("%a %b %e".into()),
        };

        let s = serialize(&c);
        let parsed = parse(&s);
        assert_eq!(parsed, c);
    }

    #[test]
    fn date_format_parses_round_trips_and_defaults_to_unset() {
        assert_eq!(parse("").date_format, None);
        assert_eq!(parse("date_format = \"\"\n").date_format, None);
        let c = parse("date_format = \"%d.%m.%Y\"\n");
        assert_eq!(c.date_format.as_deref(), Some("%d.%m.%Y"));
        assert_eq!(parse(&serialize(&c)), c);
    }

    #[test]
    fn validate_date_format_accepts_dates_and_rejects_bad_patterns() {
        assert!(validate_date_format("%d.%m.%Y").is_ok());
        assert!(validate_date_format("%a %b %e").is_ok());
        assert!(validate_date_format("%Q").is_err());
        assert!(validate_date_format("%").is_err());
        // Time fields can't be rendered from a bare date.
        assert!(validate_date_format("%H:%M").is_err());
    }

    #[test]
    fn display_date_formats_iso_and_passes_other_text_through() {
        assert_eq!(display_date("2026-05-12", None), "2026-05-12");
        assert_eq!(display_date("2026-05-12", Some("%d.%m.%Y")), "12.05.2026");
        assert_eq!(display_date("tomorrow", Some("%d.%m.%Y")), "tomorrow");
    }

    #[test]
    fn include_in_autocomplete_parses_bool_and_tag_list() {
        assert_eq!(parse("").include_in_autocomplete, None);
        assert_eq!(
            parse("include_in_autocomplete = false").include_in_autocomplete,
            None
        );
        assert_eq!(
            parse("include_in_autocomplete = true").include_in_autocomplete,
            Some(ArchiveAutocomplete::All)
        );
        // Bare words without a sigil are dropped.
        assert_eq!(
            parse("include_in_autocomplete = +work , @home, misc").include_in_autocomplete,
            Some(ArchiveAutocomplete::Tags(vec![
                "+work".into(),
                "@home".into()
            ]))
        );
        assert_eq!(
            parse("include_in_autocomplete = misc").include_in_autocomplete,
            None
        );
    }

    #[test]
    fn priorities_normalize_case_and_drop_duplicates() {
        let c = parse("priorities = a, B, a, c\n");
        assert_eq!(c.priorities, vec!['A', 'B', 'C']);
    }

    #[test]
    fn priorities_drop_invalid_entries() {
        let c = parse("priorities = A, , AB, 3, !, z\n");
        assert_eq!(c.priorities, vec!['A', 'Z']);
    }

    #[test]
    fn priorities_accept_bracketed_quoted_list() {
        let c = parse("priorities = [\"A\", \"c\", 'E']\n");
        assert_eq!(c.priorities, vec!['A', 'C', 'E']);
        let c = parse("priorities = [A, B]\n");
        assert_eq!(c.priorities, vec!['A', 'B']);
    }

    #[test]
    fn priorities_empty_value_yields_empty_vec() {
        let c = parse("priorities =\n");
        assert!(c.priorities.is_empty());
    }

    #[test]
    fn filters_round_trip() {
        let c = Config {
            filters: vec![
                ("weekly".into(), "report".into()),
                // Query may contain '=' — split_once('=') only splits the
                // first '=', so the key/value boundary stays unambiguous.
                ("waiting".into(), "due=2026".into()),
            ],
            ..Config::default()
        };
        let s = serialize(&c);
        let parsed = parse(&s);
        assert_eq!(parsed.filters, c.filters);
    }

    #[test]
    fn filter_lines_parsed_and_others_ignored() {
        let s = "theme = Dawn\nfilter.weekly = report\nbogus = 42\nfilter.waiting = @waiting\n";
        let c = parse(s);
        assert_eq!(c.theme.as_deref(), Some("Dawn"));
        assert_eq!(
            c.filters,
            vec![
                ("weekly".to_string(), "report".to_string()),
                ("waiting".to_string(), "@waiting".to_string()),
            ]
        );
    }

    #[test]
    fn filter_name_trimmed_on_parse() {
        // A hand-edited `filter.  weekly  = report` must yield the same
        // name an in-app save would, so the picker/panel don't show a
        // padded duplicate.
        let c = parse("filter.  weekly  = report\n");
        assert_eq!(
            c.filters,
            vec![("weekly".to_string(), "report".to_string())]
        );
    }

    #[test]
    fn duplicate_filter_lines_dedup_last_wins_in_place() {
        // Two `filter.weekly` lines (hand-edited config) collapse to one
        // entry, last value wins, keeping the first occurrence's position.
        let c = parse("filter.weekly = first\nfilter.other = x\nfilter.weekly = second\n");
        assert_eq!(
            c.filters,
            vec![
                ("weekly".to_string(), "second".to_string()),
                ("other".to_string(), "x".to_string()),
            ]
        );
    }

    #[test]
    fn link_templates_parsed() {
        // Values may contain `=` and `#`; a template without `{}` can't
        // place the tag's value, so it's dropped.
        let s = "link.github = https://github.com/o/r/issues/{}\n\
                 link. jira  = \"https://x.atlassian.net/browse/{}?a=b#c\"\n\
                 link.static = https://example.com\n\
                 link. = https://e/{}\n";
        let c = parse(s);
        assert_eq!(
            c.link_templates,
            vec![
                (
                    "github".to_string(),
                    "https://github.com/o/r/issues/{}".to_string()
                ),
                (
                    "jira".to_string(),
                    "https://x.atlassian.net/browse/{}?a=b#c".to_string()
                ),
            ]
        );
    }

    #[test]
    fn hide_keys_parsed_trimmed_and_round_trips() {
        // Comma-separated, surrounding whitespace trimmed, empty entries
        // dropped (trailing comma / double comma from a hand-edited file).
        let c = parse("hide_keys = uid ,  sync ,,\n");
        assert_eq!(c.hidden_keys, vec!["uid".to_string(), "sync".to_string()]);
        // serialize -> parse must reproduce the same list.
        let reparsed = parse(&serialize(&c));
        assert_eq!(reparsed.hidden_keys, c.hidden_keys);
        // Absent key leaves the list empty, not None/garbage.
        assert!(parse("theme = Dawn\n").hidden_keys.is_empty());
    }

    #[test]
    fn rejects_malformed_share_token() {
        // Too short, non-hex, uppercase OK only after normalization to
        // lower; whitespace inside. Each of these must be dropped so a
        // hand-edited config doesn't carry forward an invalid token.
        let s = "share_token = abcd\nshare_port = notanumber\n";
        let c = parse(s);
        assert_eq!(c.share_token, None);
        assert_eq!(c.share_port, None);
    }

    #[test]
    fn share_token_normalized_to_lowercase() {
        let s = format!("share_token = {}\n", "F".repeat(64));
        let c = parse(&s);
        assert_eq!(c.share_token.as_deref(), Some("f".repeat(64).as_str()));
    }

    #[test]
    fn serialize_emits_quoted_strings() {
        let c = Config {
            theme: Some("Dawn".into()),
            filters: vec![("p".into(), "say \"hi\"".into())],
            notes_dir: Some("C:\\notes".into()),
            hidden_keys: vec!["uid".into(), "sync".into()],
            show_left: Some(true),
            link_templates: vec![("gh".into(), "https://h/{}?q=\"x\"".into())],
            ..Config::default()
        };
        let out = serialize(&c);
        assert!(out.contains("theme = \"Dawn\"\n"), "{out}");
        assert!(out.contains("filter.p = \"say \\\"hi\\\"\"\n"), "{out}");
        assert!(out.contains("notes_dir = \"C:\\\\notes\"\n"), "{out}");
        assert!(out.contains("hide_keys = \"uid, sync\"\n"), "{out}");
        assert!(out.contains("show_left = true\n"), "{out}");
        assert!(
            out.contains("link.gh = \"https://h/{}?q=\\\"x\\\"\"\n"),
            "{out}"
        );
        assert_eq!(parse(&out).link_templates, c.link_templates);
    }

    #[test]
    fn quoted_values_round_trip() {
        for v in ["say \"hi\"", "\"exact\"", "C:\\notes", "a\\\"b"] {
            let c = Config {
                filters: vec![("f".into(), v.into())],
                notes_dir: Some(v.into()),
                ..Config::default()
            };
            let back = parse(&serialize(&c));
            assert_eq!(back.filters, vec![("f".to_string(), v.to_string())]);
            assert_eq!(back.notes_dir.as_deref(), Some(v));
        }
    }

    #[test]
    fn unquoted_backslashes_kept_verbatim() {
        let c = parse("notes_dir = C:\\notes\nfilter.x = a\\\"b\n");
        assert_eq!(c.notes_dir.as_deref(), Some("C:\\notes"));
        assert_eq!(c.filters[0].1, "a\\\"b");
        // Unknown escapes inside quotes are left alone too.
        assert_eq!(
            parse("notes_dir = \"C:\\notes\"\n").notes_dir.as_deref(),
            Some("C:\\notes")
        );
    }

    #[test]
    fn unknown_keys_ignored() {
        let s = "theme = Dawn\nbogus = 42\nshow_left = false\n";
        let c = parse(s);
        assert_eq!(c.theme.as_deref(), Some("Dawn"));
        assert_eq!(c.show_left, Some(false));
        assert_eq!(c.density, None);
    }

    #[test]
    fn comments_and_blanks_skipped() {
        let s = "# header\n\n  # indented comment\ntheme = Matrix\n";
        let c = parse(s);
        assert_eq!(c.theme.as_deref(), Some("Matrix"));
    }

    #[test]
    fn quoted_values_unquoted() {
        let s = "theme = \"Muted Slate\"\n";
        let c = parse(s);
        assert_eq!(c.theme.as_deref(), Some("Muted Slate"));
    }

    #[test]
    fn parses_bool_aliases() {
        assert_eq!(parse_bool("true"), Some(true));
        assert_eq!(parse_bool("on"), Some(true));
        assert_eq!(parse_bool("0"), Some(false));
        assert_eq!(parse_bool("maybe"), None);
    }

    /// Exercise the on-disk save/load round-trip via an explicit base path,
    /// so the test doesn't mutate process env (which is `unsafe` and races
    /// every other test that reads env, regardless of XDG_CONFIG_HOME).
    #[test]
    fn save_then_load_via_explicit_path() {
        let base = std::env::temp_dir().join(format!(
            "tuxedo-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&base);
        let path = Config::path_in(&base);
        assert!(path.starts_with(&base));
        assert!(path.ends_with("tuxedo/config.toml"));

        let written = Config {
            hooks: HookConfig {
                after_mutation: Some("/tmp/tuxedo-all-hook".into()),
            },
            theme: Some("Dawn".into()),
            density: Some(Density::Compact),
            sort: Some(Sort::File),
            group_by: Some(GroupBy::None),
            show_left: Some(false),
            show_right: Some(false),
            show_line_num: Some(true),
            show_task_count: Some(false),
            show_status_bar: Some(false),
            show_done: Some(true),
            show_future: Some(false),
            show_blocked: Some(false),
            share_token: None,
            share_port: None,
            filters: vec![("errand".into(), "@errand".into())],
            notes_dir: Some("/tmp/notes".into()),
            hidden_keys: vec!["uid".into()],
            include_in_autocomplete: Some(ArchiveAutocomplete::All),
            week_start: Some(WeekStart::Sunday),
            recurrence_builder: Some(false),
            link_templates: vec![("jira".into(), "https://x.atlassian.net/browse/{}".into())],
            mouse: Some(false),
            priorities: vec!['A', 'C', 'E'],
            date_format: Some("%a %b %e".into()),
        };
        written.save_to(&path).expect("save should succeed");
        assert!(path.exists());
        let loaded = Config::load_from(&path);
        assert_eq!(loaded, written);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn empty_hook_path_is_disabled() {
        assert_eq!(
            parse("hook.after_mutation = \"\"\n").hooks.after_mutation,
            None
        );
    }
}
