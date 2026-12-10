//! Persisted configuration, defaulting to
//! `${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/config.toml`.
//!
//! The file is standard TOML. Unknown keys are ignored on read and, like
//! comments and key order, kept when tuxedo rewrites the file. A file from an
//! older version that isn't valid TOML (bare-word values such as
//! `theme = Muted Slate`) is read by the legacy line-based parser and, when
//! quoting its values makes it TOML that reads the same, rewritten in place
//! on load, the original kept as a `config.toml.bak` backup. Load failures use
//! defaults; save methods return I/O errors. Explicit-path methods let
//! callers use another destination.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use toml_edit::{Document, DocumentMut, Item, Key, Table, TableLike, Value};

use crate::app::WeekStart;
use crate::app::{Density, FilterOrder, FilterSection, GroupBy, Sort};
use crate::hooks::HookConfig;
use crate::search::SearchMode;
use crate::theme::ColorMode;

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
    /// Render `due:`/`t:` dates as relative labels (`today`, `in 3d`, …).
    pub relative_dates: Option<bool>,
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
    /// this only affects display. Serialized as `hide_keys = "a, b, c"`.
    pub hidden_keys: Vec<String>,
    /// Which done.txt projects/contexts feed `+`/`@` autocomplete. `None`
    /// (the default) offers only todo.txt tags. Serialized as
    /// `include_in_autocomplete = true` or `= "+proj, @ctx"`.
    pub include_in_autocomplete: Option<ArchiveAutocomplete>,
    pub week_start: Option<WeekStart>,
    /// Whether typing `rec:` (or picking `/rec`) inside the create/edit
    /// dialog opens the recurrence builder overlay. `false` keeps the
    /// dialog a single plain text field — `rec:` is typed by hand. Defaults
    /// to `true`. Serialized as `recurrence_builder = false`.
    pub recurrence_builder: Option<bool>,
    /// Whether tuxedo looks for `todo.txt` in the current directory *and its
    /// ancestors* (first hit wins, ahead of `$TODO_FILE` / `$TODO_DIR`). Same as the `--search-up` flag. Defaults to `false`.
    /// Serialized as `search_parent_dirs = true`.
    pub search_parent_dirs: Option<bool>,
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
    /// `priorities = "A, B, C"`.
    pub priorities: Vec<char>,
    /// Whether completing the last open subtask (a task carrying `p:N`)
    /// also completes its parent (`id:N`). Defaults to `false`. Serialized
    /// as `complete_parent_with_subtasks = true`.
    pub complete_parent_with_subtasks: Option<bool>,
    /// Whether rewriting an existing task (edit, priority, tags,
    /// reschedule, complete, …) stamps it with `updated:<today>`. Creation
    /// and archive moves never do. Defaults to `false`. Serialized as
    /// `track_updated = true`.
    pub track_updated: Option<bool>,
    /// How bracket status markers (`[ ]`, `[x]`, `[!]`, ...) in task text are
    /// colored. `None` means off. Serialized as `status_markers = "fg"`.
    pub status_markers: Option<StatusMarkers>,
    /// Order of projects/contexts in the filters sidebar and the `fp`/`fc`
    /// pickers. `None` means `count`. Serialized as `filter_order = alpha`.
    pub filter_order: Option<FilterOrder>,
    /// Filters sidebar section order, normalized by
    /// [`FilterSection::parse_list`] (always all four sections, or empty
    /// for unset). Serialized as `filter_sections = saved, projects, contexts`.
    pub filter_sections: Vec<FilterSection>,
    /// How `/` search, saved filters and `tuxedo ls` terms match free text.
    /// `None` means fuzzy. Serialized as `search_mode = "substring"`.
    pub search_mode: Option<SearchMode>,
    /// Color depth: `auto` (default), `truecolor`, or `256`. Read once at
    /// startup. Serialized as `color_mode = "256"`.
    pub color_mode: Option<ColorMode>,
    /// chrono strftime pattern used to display dates (due, created,
    /// archive headers). Display-only: todo.txt stays ISO. `None` keeps
    /// the ISO `%Y-%m-%d` default. An invalid pattern is kept here so it
    /// round-trips, but `Prefs` falls back to ISO and reports it (see
    /// [`validate_date_format`]). Serialized as `date_format = "%d.%m.%Y"`.
    pub date_format: Option<String>,
    /// Board column order for the `status:` tag. Comma-separated, each
    /// entry slugged (`in progress` → `in_progress`), blanks dropped. Empty
    /// means unset; `Prefs` falls back to the built-in five columns.
    /// Serialized as `statuses = backlog, todo, done`.
    pub statuses: Vec<String>,
    /// Column untagged tasks display under. Serialized as
    /// `default_status = backlog`.
    pub default_status: Option<String>,
    /// Column that means "done": `x` and moves into/out of it keep
    /// completion and `status:` in sync. Serialized as `done_status = done`.
    pub done_status: Option<String>,
    /// Default directory for `tuxedo sync-vdir`: a vdir of `.ics` task files
    /// kept in sync with a CalDAV server by pimsync or vdirsyncer. A leading
    /// `~` is expanded. Serialized as `vdir = "~/.local/share/tasks/personal"`.
    pub vdir: Option<String>,
    /// Per-directory overrides, one per `[dir."<path>"]` table, in file
    /// order; [`links_for`] applies those covering a todo file. Only the
    /// user writes them: saves leave the tables alone.
    pub dirs: Vec<DirConfig>,
}

/// One `[dir."<path>"]` table: settings for todo files under `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirConfig {
    /// The table's key as written; a leading `~` is expanded on use, and a
    /// path that is still relative then matches nothing.
    pub path: String,
    /// `link.<key>` templates that replace global ones of the same key.
    pub link_templates: Vec<(String, String)>,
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

/// Rendering mode for bracket status markers in task rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StatusMarkers {
    /// Markers render as plain text.
    #[default]
    Off,
    /// Marker characters take the marker color.
    Fg,
    /// Marker gets a colored background.
    Bg,
}

impl StatusMarkers {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Fg => "fg",
            Self::Bg => "bg",
        }
    }
}

impl std::str::FromStr for StatusMarkers {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "off" => Ok(Self::Off),
            "fg" => Ok(Self::Fg),
            "bg" => Ok(Self::Bg),
            _ => Err(()),
        }
    }
}

impl Config {
    /// The `done_status` in effect: the configured one, else `done` when
    /// `statuses` is unset (the built-in board ends in `done`).
    pub fn effective_done_status(&self) -> Option<String> {
        self.done_status
            .clone()
            .or_else(|| self.statuses.is_empty().then(|| "done".to_string()))
    }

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
    /// from corrupt files. A legacy (non-TOML) file that [`migrate_legacy`]
    /// can convert is rewritten as TOML in place, keeping a backup; if the
    /// rewrite fails, the file stays as it was and loads all the same.
    pub fn load_from(path: &Path) -> Self {
        let Ok(s) = fs::read_to_string(path) else {
            return Self::default();
        };
        let (c, migrated) = read(&s);
        if let Some(toml) = migrated {
            let _ = write_with_backup(path, &s, &toml);
        }
        c
    }

    /// Write a config file to an explicit path. An existing TOML file is
    /// updated in place, so its comments, key order and unknown keys
    /// survive; a legacy file is first converted the same way and backed up
    /// as on load. A legacy file that can't be converted is an error rather
    /// than overwritten; a missing or empty one gets a fresh TOML document.
    /// Writes directly through a symlink when the path is one (preserving
    /// the link), otherwise uses atomic tmp-then-rename so concurrent
    /// writers don't clobber each other.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let Some(old) = fs::read_to_string(path)
            .ok()
            .filter(|s| !s.trim().is_empty())
        else {
            return write_file(path, &serialize(self));
        };
        if let Ok(mut doc) = old.parse::<DocumentMut>() {
            write_into(self, &mut doc);
            return write_file(path, &doc.to_string());
        }
        let Some(toml) = read(&old).1 else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} isn't valid TOML; fix it to save settings",
                    path.display()
                ),
            ));
        };
        let mut doc: DocumentMut = toml.parse().expect("migrate_legacy output is TOML");
        write_into(self, &mut doc);
        write_with_backup(path, &old, &doc.to_string())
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

/// Standard TOML first; a file that isn't valid TOML (bare-word values from
/// older versions, duplicate keys) falls back to [`parse_legacy`], so
/// existing configs keep loading.
fn parse(s: &str) -> Config {
    read(s).0
}

/// `s` parsed, plus its TOML rewrite when `s` is a legacy file that
/// [`migrate_legacy`] can convert. A converted file is read as TOML, so its
/// `[dir."<path>"]` tables, which the legacy reader skips, apply too.
fn read(s: &str) -> (Config, Option<String>) {
    if let Some(c) = parse_toml(s) {
        return (c, None);
    }
    let legacy = parse_legacy(s);
    match migrate_legacy(s, &legacy) {
        Some((toml, c)) => (c, Some(toml)),
        None => (legacy, None),
    }
}

/// `s` read as TOML, or `None` when it isn't valid TOML.
fn parse_toml(s: &str) -> Option<Config> {
    let doc = Document::parse(s).ok()?;
    let mut c = Config::default();
    for (k, item) in doc.as_table().iter() {
        if k == "dir" {
            parse_dirs(&mut c, item);
        } else if let Some(section) = item.as_table_like() {
            // `hook.*`, `filter.*`, `link.*`, whether written as dotted
            // keys, a `[filter]` table or an inline table.
            for (name, item) in section.iter() {
                if let Some(v) = item.as_value().and_then(toml_text) {
                    apply_entry(&mut c, k, name, &v);
                }
            }
        } else if let Some(v) = item.as_value().and_then(toml_text) {
            apply(&mut c, k, &v);
        }
    }
    Some(c)
}

/// The `[dir."<path>"]` tables under `dir`. Of their contents only `link.*`
/// templates are read, in any of the forms the global `link` accepts.
fn parse_dirs(c: &mut Config, item: &Item) {
    let Some(dirs) = item.as_table_like() else {
        return;
    };
    for (path, entry) in dirs.iter() {
        let Some(entry) = entry.as_table_like() else {
            continue;
        };
        let mut link_templates = Vec::new();
        if let Some(links) = entry.get("link").and_then(Item::as_table_like) {
            for (name, v) in links.iter() {
                if let Some(v) = v.as_value().and_then(toml_text) {
                    add_link(&mut link_templates, name.trim(), &v);
                }
            }
        }
        c.dirs.push(DirConfig {
            path: path.to_string(),
            link_templates,
        });
    }
}

/// The link templates for the todo file at `todo`: `global`, overridden by
/// every `dirs` entry whose path contains `todo`, shallowest first, so a
/// deeper entry inherits what it doesn't set. Each entry's templates
/// replace earlier ones of the same key. Paths are compared canonicalized
/// and by whole components, so `~/code/a` covers `~/code/a/main/todo.txt`
/// but not `~/code/ab/todo.txt`. Borrows `global` when no entry matches.
pub fn links_for<'a>(
    global: &'a [(String, String)],
    dirs: &[DirConfig],
    todo: &Path,
) -> Cow<'a, [(String, String)]> {
    if dirs.is_empty() {
        return Cow::Borrowed(global);
    }
    let dir = todo
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = crate::cli::canonical(dir);
    let mut matches: Vec<(usize, &DirConfig)> = dirs
        .iter()
        .filter_map(|d| {
            let path = crate::note::expand_tilde(&d.path);
            if !path.is_absolute() {
                return None;
            }
            let path = crate::cli::canonical(&path);
            dir.starts_with(&path)
                .then(|| (path.components().count(), d))
        })
        .collect();
    if matches.is_empty() {
        return Cow::Borrowed(global);
    }
    // Stable: two spellings of one directory apply in file order.
    matches.sort_by_key(|(depth, _)| *depth);
    let mut links = global.to_vec();
    for (_, d) in matches {
        for (key, template) in &d.link_templates {
            upsert(&mut links, key, template);
        }
    }
    Cow::Owned(links)
}

/// The pre-TOML reader: `key = value` lines with optional `"` quotes;
/// comments, blank lines and lines without `=` are skipped. Lines under a
/// `[hook]`, `[filter]` or `[link]` header are entries of that section;
/// lines under any other header (`[dir."…"]`, …) are skipped, since this
/// reader can't place them.
fn parse_legacy(s: &str) -> Config {
    let mut c = Config::default();
    let mut section: Option<&str> = None;
    let mut skip = false;
    for line in s.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let name = header.trim_end_matches(']').trim();
            section = ["hook", "filter", "link"].into_iter().find(|s| *s == name);
            skip = section.is_none();
            continue;
        }
        if skip {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = unquote(v.trim());
        match (section, k.split_once('.')) {
            (Some(section), _) => apply_entry(&mut c, section, k, &v),
            (None, Some((section, name))) => apply_entry(&mut c, section.trim(), name, &v),
            (None, None) => apply(&mut c, k, &v),
        }
    }
    c
}

/// The legacy file `s`, which [`parse_legacy`] read as `legacy`, rewritten
/// as TOML a line at a time: comments, blank lines, headers, indentation,
/// line endings and order stay, and only keys and values that aren't TOML,
/// or strings TOML would read differently, get quoted. Returns the TOML and
/// how it reads; `None` unless that is exactly `legacy`, apart from the
/// `[dir."<path>"]` tables the legacy reader skips. A duplicate key, or a
/// TOML array the legacy reader misread, therefore blocks the rewrite.
fn migrate_legacy(s: &str, legacy: &Config) -> Option<(String, Config)> {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    for line in s.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        match migrate_line(content) {
            Some(l) => out.push_str(&l),
            None => out.push_str(content),
        }
        out.push_str(&line[content.len()..]);
    }
    let mut c = parse_toml(&out)?;
    let dirs = std::mem::take(&mut c.dirs);
    if c != *legacy {
        return None;
    }
    c.dirs = dirs;
    Some((out, c))
}

/// The legacy `key = value` line `line` as TOML, or `None` to keep it as is.
fn migrate_line(line: &str) -> Option<String> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    let (k, v) = t.split_once('=')?;
    let (k, v) = (k.trim(), v.trim());
    let key = match k.split_once('.') {
        Some((section, name)) => format!("{}.{}", toml_key(section.trim()), toml_key(name.trim())),
        None => toml_key(k),
    };
    let text = unquote(v);
    let value = match v.parse::<Value>() {
        // A TOML array stays as written, even where the legacy reader saw
        // something else; `migrate_legacy` then refuses. Any other value
        // stays only when TOML reads it as the same text (`+2026` reads as
        // 2026 and `2026-05-12` as a date, so those get quoted).
        Ok(parsed) if parsed.is_array() || toml_text(&parsed).as_deref() == Some(&*text) => {
            v.to_string()
        }
        _ => quote(&text),
    };
    let indent = &line[..line.len() - line.trim_start().len()];
    let out = format!("{indent}{key} = {value}");
    (out != line.trim_end()).then_some(out)
}

/// `k` as a TOML key: bare when it can be, quoted otherwise.
fn toml_key(k: &str) -> String {
    Key::new(k).to_string()
}

/// Replace `path`, whose contents are `old`, with `body`, keeping `old` in
/// a new backup beside it (see [`create_backup`]). That backup is removed
/// again when the write fails, e.g. on a read-only config, so a failure
/// leaves nothing behind.
fn write_with_backup(path: &Path, old: &str, body: &str) -> io::Result<()> {
    let bak = create_backup(path, old)?;
    write_file(path, body).inspect_err(|_| {
        let _ = fs::remove_file(&bak);
    })
}

/// Write `old` to the first free one of `<name>.bak`, `<name>.bak.1`,
/// `<name>.bak.2`, … beside `path` and return its path. Existing backups
/// are never overwritten.
fn create_backup(path: &Path, old: &str) -> io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default();
    for n in 0..1000 {
        let mut bak = name.to_os_string();
        bak.push(if n == 0 {
            ".bak".to_string()
        } else {
            format!(".bak.{n}")
        });
        let bak = path.with_file_name(bak);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&bak)
        {
            Ok(mut f) => {
                return f
                    .write_all(old.as_bytes())
                    .map(|()| bak.clone())
                    .inspect_err(|_| {
                        let _ = fs::remove_file(&bak);
                    });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free config backup name",
    ))
}

/// Write `body` to `path`. Writes directly through a symlink when the path
/// is one (preserving the link), otherwise uses atomic tmp-then-rename so
/// concurrent writers don't clobber each other.
fn write_file(path: &Path, body: &str) -> io::Result<()> {
    if path.is_symlink() {
        return fs::write(path, body);
    }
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
    fs::rename(&tmp, path)
}

/// The text of a TOML value as the legacy reader saw it, so both readers
/// share one set of per-key rules: strings unwrapped, booleans and integers
/// spelled out, arrays joined with `", "` (so `["A", "C"]` reads like
/// `A, C`). Tables, floats and dates, which no key takes, yield `None`.
pub(crate) fn toml_text(v: &Value) -> Option<Cow<'_, str>> {
    Some(match v {
        Value::String(s) => Cow::Borrowed(s.value().as_str()),
        Value::Boolean(b) => Cow::Borrowed(if *b.value() { "true" } else { "false" }),
        Value::Integer(i) => Cow::Owned(i.value().to_string()),
        Value::Array(a) => Cow::Owned(
            a.iter()
                .filter_map(toml_text)
                .collect::<Vec<_>>()
                .join(", "),
        ),
        _ => return None,
    })
}

/// Apply one top-level `key = value`.
fn apply(c: &mut Config, k: &str, v: &str) {
    match k {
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
        "relative_dates" => c.relative_dates = parse_bool(v),
        // Reject anything that isn't a valid hex token so we don't
        // carry forward a corrupt value that the server would later
        // refuse to compare against.
        "share_token" if v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit()) => {
            c.share_token = Some(v.to_ascii_lowercase());
        }
        "share_port" => c.share_port = v.parse().ok(),
        "notes_dir" if !v.trim().is_empty() => c.notes_dir = Some(v.to_string()),
        "vdir" if !v.trim().is_empty() => c.vdir = Some(v.to_string()),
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
        "statuses" => c.statuses = parse_statuses(v),
        "default_status" => c.default_status = parse_status(v),
        "done_status" => c.done_status = parse_status(v),
        "week_start" => c.week_start = v.parse().ok(),
        "recurrence_builder" => c.recurrence_builder = parse_bool(v),
        "search_parent_dirs" => c.search_parent_dirs = parse_bool(v),
        "mouse" => c.mouse = parse_bool(v),
        "color_mode" => c.color_mode = v.parse().ok(),
        "date_format" => c.date_format = (!v.is_empty()).then(|| v.to_string()),
        "search_mode" => c.search_mode = v.parse().ok(),
        "filter_order" => c.filter_order = v.parse().ok(),
        "filter_sections" => c.filter_sections = FilterSection::parse_list(v),
        "status_markers" => c.status_markers = v.parse().ok(),
        "track_updated" => c.track_updated = parse_bool(v),
        "complete_parent_with_subtasks" => c.complete_parent_with_subtasks = parse_bool(v),
        "include_in_autocomplete" => {
            c.include_in_autocomplete = ArchiveAutocomplete::parse(v);
        }
        _ => {} // forward-compatible: ignore unknowns
    }
}

/// Apply one `section.name = value` entry.
fn apply_entry(c: &mut Config, section: &str, name: &str, v: &str) {
    let name = name.trim();
    match section {
        "hook" if name == "before_mutation" => {
            c.hooks.before_mutation = (!v.trim().is_empty()).then(|| PathBuf::from(v));
        }
        "hook" if name == "after_mutation" => {
            c.hooks.after_mutation = (!v.trim().is_empty()).then(|| PathBuf::from(v));
        }
        // Saved searches: `filter.<name> = <query>`. The query may itself
        // contain `=`. A repeated name (legacy files only; TOML rejects
        // duplicate keys) collapses to one entry, last value wins, position
        // of the first occurrence kept — matching `upsert`'s semantics.
        "filter" if !name.is_empty() => upsert(&mut c.filters, name, v),
        "link" => add_link(&mut c.link_templates, name, v),
        _ => {} // forward-compatible: ignore unknowns
    }
}

/// Add the link template `link.<name> = v`, with the same name and repeat
/// rules as `filter.`. A template without `{}` can't carry the tag's value,
/// so it's dropped like any other invalid value.
fn add_link(links: &mut Vec<(String, String)>, name: &str, v: &str) {
    if !name.is_empty() && v.contains(crate::link::PLACEHOLDER) {
        upsert(links, name, v);
    }
}

/// Replace the value for `name` in place, or append a new pair.
fn upsert(pairs: &mut Vec<(String, String)>, name: &str, value: &str) {
    match pairs.iter_mut().find(|(n, _)| n.as_str() == name) {
        Some((_, v)) => *v = value.to_string(),
        None => pairs.push((name.to_string(), value.to_string())),
    }
}

/// A fresh TOML document for `c`. String values are written as quoted,
/// escaped TOML basic strings (see [`quote`]); booleans and numbers stay
/// bare; `hook.*`, `filter.*` and `link.*` are dotted keys.
fn serialize(c: &Config) -> String {
    let mut doc = DocumentMut::new();
    write_into(c, &mut doc);
    format!("# tuxedo config\n{doc}")
}

/// Store every field of `c` but `dirs` in `doc`: set keys are written (an
/// unchanged value keeps its exact spelling), unset ones removed, and keys
/// tuxedo doesn't know, like the user-written `dir` tables, left alone. New
/// keys are appended in a fixed order.
fn write_into(c: &Config, doc: &mut DocumentMut) {
    let root = doc.as_table_mut();
    let before_mutation = c.hooks.before_mutation.as_ref();
    set_in(
        root,
        "hook",
        "before_mutation",
        before_mutation.map(|p| string(&p.to_string_lossy())),
    );
    let after_mutation = c.hooks.after_mutation.as_ref();
    set_in(
        root,
        "hook",
        "after_mutation",
        after_mutation.map(|p| string(&p.to_string_lossy())),
    );
    set(root, "theme", c.theme.as_deref().map(string));
    set(root, "density", c.density.map(|v| string(&v.to_string())));
    set(root, "sort", c.sort.map(|v| string(&v.to_string())));
    set(root, "group_by", c.group_by.map(|v| string(&v.to_string())));
    for (key, v) in [
        ("show_left", c.show_left),
        ("show_right", c.show_right),
        ("show_line_num", c.show_line_num),
        ("show_task_count", c.show_task_count),
        ("show_status_bar", c.show_status_bar),
        ("show_done", c.show_done),
        ("show_future", c.show_future),
        ("show_blocked", c.show_blocked),
        ("relative_dates", c.relative_dates),
        ("track_updated", c.track_updated),
        (
            "complete_parent_with_subtasks",
            c.complete_parent_with_subtasks,
        ),
    ] {
        set(root, key, v.map(Value::from));
    }
    set(root, "share_token", c.share_token.as_deref().map(string));
    set(
        root,
        "share_port",
        c.share_port.map(|v| Value::from(i64::from(v))),
    );
    sync_section(root, "filter", &c.filters);
    sync_section(root, "link", &c.link_templates);
    set(root, "notes_dir", c.notes_dir.as_deref().map(string));
    set(root, "vdir", c.vdir.as_deref().map(string));
    let hidden = (!c.hidden_keys.is_empty()).then(|| string(&c.hidden_keys.join(", ")));
    set(root, "hide_keys", hidden);
    let priorities = (!c.priorities.is_empty()).then(|| {
        let joined: Vec<String> = c.priorities.iter().map(char::to_string).collect();
        string(&joined.join(", "))
    });
    set(root, "priorities", priorities);
    let statuses = (!c.statuses.is_empty()).then(|| string(&c.statuses.join(", ")));
    set(root, "statuses", statuses);
    set(
        root,
        "default_status",
        c.default_status.as_deref().map(string),
    );
    set(root, "done_status", c.done_status.as_deref().map(string));
    set(
        root,
        "week_start",
        c.week_start.map(|v| string(&v.to_string())),
    );
    set(
        root,
        "recurrence_builder",
        c.recurrence_builder.map(Value::from),
    );
    set(
        root,
        "search_parent_dirs",
        c.search_parent_dirs.map(Value::from),
    );
    set(root, "mouse", c.mouse.map(Value::from));
    set(
        root,
        "color_mode",
        c.color_mode.map(|v| string(&v.to_string())),
    );
    set(root, "date_format", c.date_format.as_deref().map(string));
    set(
        root,
        "search_mode",
        c.search_mode.map(|v| string(&v.to_string())),
    );
    set(
        root,
        "filter_order",
        c.filter_order.map(|v| string(&v.to_string())),
    );
    let sections = (!c.filter_sections.is_empty()).then(|| {
        let joined: Vec<String> = c.filter_sections.iter().map(ToString::to_string).collect();
        string(&joined.join(", "))
    });
    set(root, "filter_sections", sections);
    set(
        root,
        "status_markers",
        c.status_markers.map(|v| string(v.as_str())),
    );
    let autocomplete = c.include_in_autocomplete.as_ref().map(|a| match a {
        ArchiveAutocomplete::All => Value::from(true),
        ArchiveAutocomplete::Tags(tags) => string(&tags.join(", ")),
    });
    set(root, "include_in_autocomplete", autocomplete);
}

/// Set `key` to `new`, or remove it when `None`. A value that already reads
/// the same (per [`toml_text`]) is left byte-for-byte alone, so a
/// hand-written array or literal string survives; a changed one keeps its
/// spacing and trailing comment.
fn set(table: &mut dyn TableLike, key: &str, new: Option<Value>) {
    let Some(mut new) = new else {
        remove(table, key);
        return;
    };
    if let Some(Item::Value(old)) = table.get_mut(key) {
        if toml_text(old) != toml_text(&new) {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        return;
    }
    table.insert(key, Item::Value(new));
}

/// Remove `key`, handing the comments above it to the value that follows
/// in the same table so removing e.g. `hide_keys = ""` keeps its comment.
fn remove(table: &mut dyn TableLike, key: &str) {
    let Some(prefix) = table
        .get_key_value(key)
        .and_then(|(k, _)| k.leaf_decor().prefix())
        .and_then(|p| p.as_str())
        .filter(|p| p.contains('#'))
        .map(str::to_string)
    else {
        table.remove(key);
        return;
    };
    let next = table
        .iter()
        .skip_while(|(k, _)| *k != key)
        .nth(1)
        .filter(|(_, item)| item.is_value())
        .map(|(k, _)| k.to_string());
    table.remove(key);
    if let Some(mut next) = next.as_deref().and_then(|n| table.key_mut(n)) {
        let decor = next.leaf_decor_mut();
        let rest = decor.prefix().and_then(|p| p.as_str()).unwrap_or("");
        let merged = format!("{prefix}{rest}");
        decor.set_prefix(merged);
    }
}

/// [`set`] `name.key`, creating the `name` section when needed and
/// dropping it once empty.
fn set_in(root: &mut Table, name: &str, key: &str, new: Option<Value>) {
    if new.is_some() || root.get(name).is_some_and(Item::is_table_like) {
        set(section(root, name), key, new);
        drop_if_empty(root, name);
    }
}

/// Make section `name` hold exactly `pairs`: entries already on disk keep
/// their place and formatting, missing ones are removed, new ones appended.
fn sync_section(root: &mut Table, name: &str, pairs: &[(String, String)]) {
    if let Some(table) = root.get_mut(name).and_then(Item::as_table_like_mut) {
        let stale: Vec<String> = table
            .iter()
            .filter(|(k, _)| !pairs.iter().any(|(n, _)| n == k))
            .map(|(k, _)| k.to_string())
            .collect();
        for k in &stale {
            table.remove(k);
        }
    }
    for (k, v) in pairs {
        set(section(root, name), k, Some(string(v)));
    }
    drop_if_empty(root, name);
}

/// The table under `name`; a missing (or non-table) entry becomes an empty
/// table written as dotted keys (`name.key = …`).
fn section<'a>(root: &'a mut Table, name: &str) -> &'a mut dyn TableLike {
    if !root.get(name).is_some_and(Item::is_table_like) {
        let mut table = Table::new();
        table.set_implicit(true);
        table.set_dotted(true);
        root.insert(name, Item::Table(table));
    }
    root.get_mut(name)
        .and_then(Item::as_table_like_mut)
        .expect("ensured above")
}

/// Remove section `name` once it holds no keys, unless it is a `[name]`
/// header table decorated with comments (as the example config ships its
/// commented-out sections): dropping it would drop those comments too.
fn drop_if_empty(root: &mut Table, name: &str) {
    let drop = match root.get(name) {
        Some(Item::Table(t)) => {
            t.is_empty()
                && (t.is_implicit()
                    || t.is_dotted()
                    || !t
                        .decor()
                        .prefix()
                        .and_then(|p| p.as_str())
                        .is_some_and(|p| p.contains('#')))
        }
        Some(item) => item.as_table_like().is_some_and(|t| t.is_empty()),
        None => false,
    };
    if drop {
        root.remove(name);
    }
}

/// A TOML string value spelled as a basic (`"…"`) string; toml_edit's own
/// default would switch to a `'…'` literal for values containing `"` or `\`.
fn string(s: &str) -> Value {
    quote(s)
        .parse()
        .expect("quote emits a valid TOML basic string")
}

/// Render `s` as a TOML basic string: wrapped in `"`, with `\` and `"`
/// escaped, and control characters as escape sequences.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A single slugged status value; blank means unset.
fn parse_status(v: &str) -> Option<String> {
    let s = crate::core::filter::status_slug(unquote_entry(v.trim()));
    (!s.is_empty()).then_some(s)
}

/// Board columns: `a, b, c` or the TOML-array form `["a", "b"]`, each
/// entry slugged (`in progress` → `in_progress`), blanks and repeats
/// dropped.
fn parse_statuses(v: &str) -> Vec<String> {
    let v = v.trim();
    let v = v
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(v);
    let mut out: Vec<String> = Vec::new();
    for entry in v.split(',') {
        let s = crate::core::filter::status_slug(unquote_entry(entry.trim()));
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// `entry` without one pair of surrounding `"` or `'` quotes.
fn unquote_entry(entry: &str) -> &str {
    ['"', '\'']
        .iter()
        .find_map(|&q| entry.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(entry)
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
        let entry = unquote_entry(entry);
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
    fn saving_into_example_config_keeps_every_comment() {
        let example = include_str!("../docs/config.example.toml");
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-example-save-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp config");
        let path = dir.join("config.toml");
        fs::write(&path, example).expect("temp config");
        let mut c = Config::load_from(&path);
        c.relative_dates = Some(true);
        c.save_to(&path).expect("temp config");
        let saved = fs::read_to_string(&path).expect("temp config");
        let _ = fs::remove_dir_all(&dir);
        for line in example.lines().filter(|l| l.trim_start().starts_with('#')) {
            assert!(saved.lines().any(|s| s == line), "lost {line:?}");
        }
        for header in ["[hook]", "[filter]", "[link]"] {
            assert!(saved.lines().any(|s| s == header), "lost {header}");
        }
    }

    #[test]
    fn legacy_values_toml_reads_differently_get_quoted() {
        assert_eq!(
            migrate_line("filter.y = +2026").as_deref(),
            Some("filter.y = \"+2026\"")
        );
        assert_eq!(
            migrate_line("filter.d = 2026-05-12").as_deref(),
            Some("filter.d = \"2026-05-12\"")
        );
        assert_eq!(migrate_line("x = 1.5").as_deref(), Some("x = \"1.5\""));
        assert_eq!(migrate_line("share_port = 18080"), None);
        assert_eq!(migrate_line("color_mode = 256"), None);
        assert_eq!(migrate_line("search_parent_dirs = true"), None);
        let s = "filter.y = +2026\nfilter.d = 2026-05-12\nshare_port = 18080\n";
        let (_, c) = migrate_legacy(s, &parse_legacy(s)).expect("migrates");
        assert_eq!(
            c.filters,
            vec![
                ("y".to_string(), "+2026".to_string()),
                ("d".to_string(), "2026-05-12".to_string())
            ]
        );
    }

    #[test]
    fn mouse_key_parses_and_defaults_to_capture_on() {
        assert_eq!(parse("mouse = false\n").mouse, Some(false));
        assert_eq!(parse("").mouse, None);
        assert!(crate::app::Prefs::from_config(Config::default()).mouse);
        assert!(!crate::app::Prefs::from_config(parse("mouse = false\n")).mouse);
    }

    #[test]
    fn complete_parent_with_subtasks_parses_and_defaults_off() {
        assert_eq!(
            parse("complete_parent_with_subtasks = true\n").complete_parent_with_subtasks,
            Some(true)
        );
        assert_eq!(parse("").complete_parent_with_subtasks, None);
    }

    #[test]
    fn track_updated_key_parses_and_defaults_off() {
        assert_eq!(parse("track_updated = true\n").track_updated, Some(true));
        assert_eq!(parse("").track_updated, None);
    }

    #[test]
    fn search_mode_parses_and_defaults_to_fuzzy() {
        assert_eq!(
            parse("search_mode = \"substring\"\n").search_mode,
            Some(SearchMode::Substring)
        );
        assert_eq!(
            parse("search_mode = fuzzy\n").search_mode,
            Some(SearchMode::Fuzzy)
        );
        assert_eq!(parse("search_mode = regex\n").search_mode, None);
        let prefs = crate::app::Prefs::from_config(Config::default());
        assert_eq!(prefs.search_mode, SearchMode::Fuzzy);
    }

    #[test]
    fn color_mode_parses_and_rejects_unknown() {
        assert_eq!(
            parse("color_mode = 256\n").color_mode,
            Some(ColorMode::Ansi256)
        );
        assert_eq!(
            parse("color_mode = \"truecolor\"\n").color_mode,
            Some(ColorMode::Truecolor)
        );
        assert_eq!(
            parse("color_mode = auto\n").color_mode,
            Some(ColorMode::Auto)
        );
        assert_eq!(parse("color_mode = 16\n").color_mode, None);
        assert_eq!(parse("").color_mode, None);
    }

    #[test]
    fn round_trips() {
        let c = Config {
            hooks: HookConfig {
                before_mutation: Some("/opt/tuxedo/hooks/guard".into()),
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
            relative_dates: Some(true),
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
            search_parent_dirs: Some(true),
            link_templates: vec![("github".into(), "https://github.com/o/r/issues/{}".into())],
            mouse: Some(false),
            search_mode: Some(SearchMode::Substring),
            priorities: vec!['A', 'C', 'E'],
            complete_parent_with_subtasks: Some(true),
            track_updated: Some(true),
            status_markers: Some(StatusMarkers::Bg),
            filter_order: Some(FilterOrder::Alpha),
            filter_sections: vec![
                FilterSection::Saved,
                FilterSection::Statuses,
                FilterSection::Contexts,
                FilterSection::Projects,
            ],
            date_format: Some("%a %b %e".into()),
            color_mode: Some(ColorMode::Ansi256),
            statuses: vec!["todo".into(), "in_dev".into(), "shipped".into()],
            default_status: Some("todo".into()),
            done_status: Some("shipped".into()),
            vdir: Some("~/.local/share/tasks/personal".into()),
            dirs: Vec::new(),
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
    fn filter_order_parses_known_values_only() {
        assert_eq!(parse("").filter_order, None);
        assert_eq!(
            parse("filter_order = alpha").filter_order,
            Some(FilterOrder::Alpha)
        );
        assert_eq!(
            parse("filter_order = \"count\"").filter_order,
            Some(FilterOrder::Count)
        );
        assert_eq!(parse("filter_order = random").filter_order, None);
    }

    #[test]
    fn filter_sections_normalize_order() {
        use FilterSection::{Contexts, Projects, Saved, Statuses};
        let sections = |v: &str| parse(&format!("filter_sections = {v}")).filter_sections;
        assert_eq!(
            sections("saved, projects, statuses, contexts"),
            [Saved, Projects, Statuses, Contexts]
        );
        // Missing sections are appended in default order.
        assert_eq!(sections("saved"), [Saved, Projects, Contexts, Statuses]);
        assert_eq!(sections("contexts"), [Contexts, Projects, Statuses, Saved]);
        assert_eq!(sections("statuses"), [Statuses, Projects, Contexts, Saved]);
        // Unknown and duplicate names are ignored; whitespace is forgiven.
        assert_eq!(
            sections(" contexts ,bogus, contexts,,saved"),
            [Contexts, Saved, Projects, Statuses]
        );
        // Nothing usable means unset.
        assert!(sections("bogus, ").is_empty());
        assert!(sections("").is_empty());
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
        // In a legacy (non-TOML) file, escapes other than `\\` and `\"`
        // inside quotes are left alone too. Standard TOML decodes `\n`, so
        // a TOML file spells a Windows path as a literal string instead.
        assert_eq!(
            parse("theme = Dawn\nnotes_dir = \"C:\\notes\"\n")
                .notes_dir
                .as_deref(),
            Some("C:\\notes")
        );
        assert_eq!(
            parse("notes_dir = 'C:\\notes'\n").notes_dir.as_deref(),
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
                before_mutation: Some("/tmp/tuxedo-guard".into()),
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
            relative_dates: Some(false),
            share_token: None,
            share_port: None,
            filters: vec![("errand".into(), "@errand".into())],
            notes_dir: Some("/tmp/notes".into()),
            hidden_keys: vec!["uid".into()],
            include_in_autocomplete: Some(ArchiveAutocomplete::All),
            week_start: Some(WeekStart::Sunday),
            recurrence_builder: Some(false),
            search_parent_dirs: Some(true),
            link_templates: vec![("jira".into(), "https://x.atlassian.net/browse/{}".into())],
            mouse: Some(false),
            search_mode: Some(SearchMode::Substring),
            priorities: vec!['A', 'C', 'E'],
            complete_parent_with_subtasks: Some(false),
            track_updated: Some(false),
            status_markers: Some(StatusMarkers::Bg),
            filter_order: Some(FilterOrder::Count),
            filter_sections: Vec::new(),
            date_format: Some("%a %b %e".into()),
            color_mode: Some(ColorMode::Truecolor),
            statuses: Vec::new(),
            default_status: None,
            done_status: None,
            vdir: None,
            dirs: Vec::new(),
        };
        written.save_to(&path).expect("save should succeed");
        assert!(path.exists());
        let loaded = Config::load_from(&path);
        assert_eq!(loaded, written);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn statuses_are_slugged_deduped_and_blanks_dropped() {
        let c = parse("statuses = backlog, in progress, , in  progress, done\n");
        assert_eq!(c.statuses, ["backlog", "in_progress", "done"]);
        let c = parse("default_status = in review\ndone_status = \n");
        assert_eq!(c.default_status.as_deref(), Some("in_review"));
        assert_eq!(c.done_status, None);
    }

    #[test]
    fn statuses_read_as_toml_array_or_string_and_save_back() {
        let c =
            parse("statuses = [\"todo\", \"in review\", \"todo\"]\ndone_status = \"in review\"\n");
        assert_eq!(c.statuses, ["todo", "in_review"]);
        assert_eq!(c.done_status.as_deref(), Some("in_review"));
        let c = parse("statuses = \"todo, shipped\"\ndefault_status = 'todo'\n");
        assert_eq!(c.statuses, ["todo", "shipped"]);
        assert_eq!(c.default_status.as_deref(), Some("todo"));
        let reparsed = parse(&serialize(&c));
        assert_eq!(reparsed.statuses, c.statuses);
        assert_eq!(reparsed.default_status, c.default_status);
    }

    #[test]
    fn empty_hook_path_is_disabled() {
        assert_eq!(
            parse("hook.after_mutation = \"\"\n").hooks.after_mutation,
            None
        );
        assert_eq!(
            parse("hook.before_mutation = \"\"\n").hooks.before_mutation,
            None
        );
    }

    fn temp_config(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tuxedo-config-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("config.toml")
    }

    #[test]
    fn standard_toml_forms_parse() {
        let s = r#"
# comment
theme = 'Muted Slate'
show_left = false
share_port = 18080
hide_keys = ["uid", "sync"]
priorities = ["a", "C"]
include_in_autocomplete = ["+garden", "@errands"]
recurrence_builder = true
notes_dir = 'C:\notes'
search_parent_dirs = true
color_mode = 256
date_format = '%d.%m.%Y'
relative_dates = true
search_mode = "substring"
filter_order = "alpha"
filter_sections = ["saved", "projects"]
status_markers = "bg"
track_updated = true
link = { github = "https://github.com/o/r/issues/{}" }
future_option = { nested = [1, 2] }

[hook]
after_mutation = "/bin/hook"
before_mutation = "/bin/guard"

[filter]
weekly = "report" # trailing comment
"a b" = "due=2026"
"#;
        assert!(Document::parse(s).is_ok());
        let c = parse(s);
        assert_eq!(c.theme.as_deref(), Some("Muted Slate"));
        assert_eq!(c.show_left, Some(false));
        assert_eq!(c.share_port, Some(18080));
        assert_eq!(c.hidden_keys, vec!["uid".to_string(), "sync".to_string()]);
        assert_eq!(c.priorities, vec!['A', 'C']);
        assert_eq!(
            c.include_in_autocomplete,
            Some(ArchiveAutocomplete::Tags(vec![
                "+garden".into(),
                "@errands".into()
            ]))
        );
        assert_eq!(c.recurrence_builder, Some(true));
        assert_eq!(c.search_parent_dirs, Some(true));
        assert_eq!(c.color_mode, Some(ColorMode::Ansi256));
        assert_eq!(c.date_format.as_deref(), Some("%d.%m.%Y"));
        assert_eq!(c.relative_dates, Some(true));
        assert_eq!(c.search_mode, Some(SearchMode::Substring));
        assert_eq!(c.filter_order, Some(FilterOrder::Alpha));
        assert_eq!(
            c.filter_sections,
            [
                FilterSection::Saved,
                FilterSection::Projects,
                FilterSection::Contexts,
                FilterSection::Statuses
            ]
        );
        assert_eq!(c.status_markers, Some(StatusMarkers::Bg));
        assert_eq!(c.track_updated, Some(true));
        assert_eq!(c.notes_dir.as_deref(), Some("C:\\notes"));
        assert_eq!(
            c.link_templates,
            vec![(
                "github".to_string(),
                "https://github.com/o/r/issues/{}".to_string()
            )]
        );
        assert_eq!(c.hooks.after_mutation, Some(PathBuf::from("/bin/hook")));
        assert_eq!(c.hooks.before_mutation, Some(PathBuf::from("/bin/guard")));
        assert_eq!(
            c.filters,
            vec![
                ("weekly".to_string(), "report".to_string()),
                ("a b".to_string(), "due=2026".to_string()),
            ]
        );
    }

    #[test]
    fn legacy_constructs_fall_back_to_line_parser() {
        for line in [
            "theme = Muted Slate",
            "priorities = A, C, E",
            "hide_keys = uid, sync",
            "filter.weekly = due:today +work",
            "link.github = https://github.com/o/r/issues/{}",
            "hook.after_mutation = /opt/tuxedo/hook",
            "hook.before_mutation = /opt/tuxedo/guard",
            "date_format = %d.%m.%Y",
            "relative_dates = yes",
            "search_mode = substring",
            "filter_order = alpha",
            "filter_sections = saved, projects",
            "status_markers = fg",
            "track_updated = on",
        ] {
            assert!(Document::parse(line).is_err(), "{line:?} is valid TOML");
        }
        assert_eq!(
            parse("theme = Muted Slate\n").theme.as_deref(),
            Some("Muted Slate")
        );
        assert_eq!(
            parse("priorities = A, C, E\n").priorities,
            vec!['A', 'C', 'E']
        );
        assert_eq!(
            parse("hide_keys = uid, sync\n").hidden_keys,
            vec!["uid".to_string(), "sync".to_string()]
        );
        assert_eq!(
            parse("filter.weekly = due:today +work\n").filters,
            vec![("weekly".to_string(), "due:today +work".to_string())]
        );
        assert_eq!(
            parse("link.github = https://github.com/o/r/issues/{}\n").link_templates,
            vec![(
                "github".to_string(),
                "https://github.com/o/r/issues/{}".to_string()
            )]
        );
        assert_eq!(
            parse("hook.after_mutation = /opt/tuxedo/hook\n")
                .hooks
                .after_mutation,
            Some(PathBuf::from("/opt/tuxedo/hook"))
        );
        assert_eq!(
            parse("hook.before_mutation = /opt/tuxedo/guard\n")
                .hooks
                .before_mutation,
            Some(PathBuf::from("/opt/tuxedo/guard"))
        );
        assert_eq!(
            parse("date_format = %d.%m.%Y\n").date_format.as_deref(),
            Some("%d.%m.%Y")
        );
        assert_eq!(parse("relative_dates = yes\n").relative_dates, Some(true));
        assert_eq!(
            parse("search_mode = substring\n").search_mode,
            Some(SearchMode::Substring)
        );
        assert_eq!(
            parse("filter_order = alpha\n").filter_order,
            Some(FilterOrder::Alpha)
        );
        assert_eq!(
            parse("filter_sections = saved, contexts\n").filter_sections,
            [
                FilterSection::Saved,
                FilterSection::Contexts,
                FilterSection::Projects,
                FilterSection::Statuses
            ]
        );
        assert_eq!(
            parse("status_markers = fg\n").status_markers,
            Some(StatusMarkers::Fg)
        );
        assert_eq!(parse("track_updated = on\n").track_updated, Some(true));
        // One bare value sends the whole file through the legacy reader;
        // its valid lines still load.
        let c = parse("show_left = false\ntheme = Muted Slate\n");
        assert_eq!(c.show_left, Some(false));
        assert_eq!(c.theme.as_deref(), Some("Muted Slate"));
    }

    #[test]
    fn loading_a_legacy_file_migrates_it_to_toml() {
        let path = temp_config("migrate");
        let legacy = "\
# my setup
theme = Muted Slate
density = compact
priorities = A, C, E
hide_keys = uid, sync
include_in_autocomplete = +garden, @errands
notes_dir = C:\\notes
filter.weekly = due:today +work
filter.my list = say \"hi\"
link.github = https://github.com/o/r/issues/{}
hook.after_mutation = /opt/tuxedo/hook
hook.before_mutation = /opt/tuxedo/guard
share_port = 18080
search_parent_dirs = true
color_mode = 256
date_format = %a %b %e
relative_dates = on
search_mode = substring
filter_order = alpha
filter_sections = contexts, saved
status_markers = fg
track_updated = yes
";
        fs::write(&path, legacy).expect("write legacy");
        let loaded = Config::load_from(&path);
        assert_eq!(loaded, parse_legacy(legacy));
        assert_eq!(loaded.theme.as_deref(), Some("Muted Slate"));
        assert_eq!(loaded.filters.len(), 2);
        assert_eq!(loaded.color_mode, Some(ColorMode::Ansi256));
        assert_eq!(loaded.relative_dates, Some(true));
        assert_eq!(
            loaded.hooks.before_mutation,
            Some(PathBuf::from("/opt/tuxedo/guard"))
        );

        // Loading rewrote the file: comments and order kept, only the
        // values (and keys) that aren't TOML quoted.
        let migrated = fs::read_to_string(&path).expect("read migrated");
        assert_eq!(
            migrated,
            "\
# my setup
theme = \"Muted Slate\"
density = \"compact\"
priorities = \"A, C, E\"
hide_keys = \"uid, sync\"
include_in_autocomplete = \"+garden, @errands\"
notes_dir = \"C:\\\\notes\"
filter.weekly = \"due:today +work\"
filter.\"my list\" = \"say \\\"hi\\\"\"
link.github = \"https://github.com/o/r/issues/{}\"
hook.after_mutation = \"/opt/tuxedo/hook\"
hook.before_mutation = \"/opt/tuxedo/guard\"
share_port = 18080
search_parent_dirs = true
color_mode = 256
date_format = \"%a %b %e\"
relative_dates = \"on\"
search_mode = \"substring\"
filter_order = \"alpha\"
filter_sections = \"contexts, saved\"
status_markers = \"fg\"
track_updated = \"yes\"
"
        );
        assert_eq!(
            fs::read_to_string(path.with_file_name("config.toml.bak")).expect("backup"),
            legacy
        );
        assert_eq!(Config::load_from(&path), loaded);

        // A save spells values the way tuxedo writes them.
        loaded.save_to(&path).expect("save");
        let body = fs::read_to_string(&path).expect("read back");
        assert!(body.contains("relative_dates = true\n"), "{body}");
        assert!(body.contains("track_updated = true\n"), "{body}");
        assert!(
            body.contains("filter_sections = \"contexts, saved, projects, statuses\"\n"),
            "{body}"
        );
        assert!(body.starts_with("# my setup\n"), "{body}");
        assert_eq!(Config::load_from(&path), loaded);

        // Saving the migrated file again is a no-op.
        loaded.save_to(&path).expect("save again");
        assert_eq!(fs::read_to_string(&path).expect("read again"), body);
        let _ = fs::remove_dir_all(path.parent().expect("temp dir"));
    }

    #[test]
    fn legacy_file_toml_would_read_differently_is_left_alone() {
        for legacy in [
            // TOML rejects the duplicate key; the line reader keeps the last.
            "theme = Dawn\ntheme = Muted Slate\n",
            // The line reader misreads the valid TOML array next to the typo.
            "hide_keys = [\"uid\", \"sync\"]\ntheme = Muted Slate\n",
        ] {
            let path = temp_config("no-migrate");
            fs::write(&path, legacy).expect("write legacy");
            let c = Config::load_from(&path);
            assert_eq!(c.theme.as_deref(), Some("Muted Slate"));
            assert_eq!(fs::read_to_string(&path).expect("read back"), legacy);
            assert!(!path.with_file_name("config.toml.bak").exists());
            // Saving must not overwrite the file with what was misread.
            let err = c.save_to(&path).expect_err("save into unconvertible file");
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert_eq!(fs::read_to_string(&path).expect("read back"), legacy);
            let _ = fs::remove_dir_all(path.parent().expect("temp dir"));
        }
    }

    #[test]
    fn legacy_typo_next_to_dir_tables_migrates_and_keeps_them() {
        let path = temp_config("migrate-dirs");
        let legacy =
            "# keep me\ntheme = Muted Slate\n\n[dir.\"/p\"]\nlink.github = \"https://g/p/{}\"\n";
        fs::write(&path, legacy).expect("write legacy");
        let c = Config::load_from(&path);
        assert_eq!(
            fs::read_to_string(&path).expect("read migrated"),
            "# keep me\ntheme = \"Muted Slate\"\n\n[dir.\"/p\"]\nlink.github = \"https://g/p/{}\"\n"
        );
        // The directory override applies right away, not after a restart.
        assert_eq!(
            c.dirs,
            vec![DirConfig {
                path: "/p".into(),
                link_templates: vec![("github".into(), "https://g/p/{}".into())],
            }]
        );
        let mut changed = c.clone();
        changed.theme = Some("Nord".into());
        changed.save_to(&path).expect("save");
        assert_eq!(
            fs::read_to_string(&path).expect("read saved"),
            "# keep me\ntheme = \"Nord\"\n\n[dir.\"/p\"]\nlink.github = \"https://g/p/{}\"\n"
        );
        let _ = fs::remove_dir_all(path.parent().expect("temp dir"));
    }

    #[test]
    fn migration_keeps_line_endings_and_indentation() {
        let legacy = "theme = Dawn\r\n  density = compact\r\nshow_left = false";
        let (c, toml) = read(legacy);
        assert_eq!(
            toml.as_deref(),
            Some("theme = \"Dawn\"\r\n  density = \"compact\"\r\nshow_left = false")
        );
        assert_eq!(c, parse_legacy(legacy));
    }

    #[test]
    fn migration_never_overwrites_an_existing_backup() {
        let path = temp_config("migrate-backup");
        let bak = path.with_file_name("config.toml.bak");
        fs::write(&bak, "mine\n").expect("write own backup");
        fs::write(&path, "theme = Dawn\n").expect("write legacy");
        Config::load_from(&path);
        assert_eq!(fs::read_to_string(&bak).expect("own backup"), "mine\n");
        assert_eq!(
            fs::read_to_string(path.with_file_name("config.toml.bak.1")).expect("new backup"),
            "theme = Dawn\n"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("read migrated"),
            "theme = \"Dawn\"\n"
        );
        let _ = fs::remove_dir_all(path.parent().expect("temp dir"));
    }

    /// A dotfile symlink to a read-only target can't be rewritten: the
    /// config loads unchanged and the migration leaves no backup of its own,
    /// while one the user made survives.
    #[cfg(unix)]
    #[test]
    fn failed_migration_removes_only_its_own_backup() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_config("migrate-readonly");
        let target = path.with_file_name("target.toml");
        let bak = path.with_file_name("config.toml.bak");
        fs::write(&target, "theme = Dawn\n").expect("write target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).expect("chmod");
        std::os::unix::fs::symlink(&target, &path).expect("symlink");
        fs::write(&bak, "mine\n").expect("write own backup");
        assert_eq!(Config::load_from(&path).theme.as_deref(), Some("Dawn"));
        assert_eq!(fs::read_to_string(&path).expect("read"), "theme = Dawn\n");
        assert_eq!(fs::read_to_string(&bak).expect("own backup"), "mine\n");
        assert!(!path.with_file_name("config.toml.bak.1").exists());
        let _ = fs::remove_dir_all(path.parent().expect("temp dir"));
    }

    #[test]
    fn legacy_reader_reads_known_tables_and_skips_dir_tables() {
        // The line reader must not mistake a directory's `link.github` for
        // the global one.
        let c = parse_legacy(
            "theme = Dawn\n\n[link]\ngitlab = https://l/{}\n\n[dir.\"/p\"]\nlink.github = \"https://g/p/{}\"\n",
        );
        assert_eq!(c.theme.as_deref(), Some("Dawn"));
        assert_eq!(
            c.link_templates,
            vec![("gitlab".to_string(), "https://l/{}".to_string())]
        );
        assert!(c.dirs.is_empty());
    }

    #[test]
    fn dir_links_stack_from_shallowest_to_deepest_matching_path() {
        let root = temp_config("dirs")
            .parent()
            .expect("temp dir")
            .to_path_buf();
        for d in ["a/main/sub", "ab"] {
            fs::create_dir_all(root.join(d)).expect("create dir");
        }
        let key = |rel: &str| quote(&root.join(rel).to_string_lossy());
        let s = format!(
            "link.github = \"https://g/global/{{}}\"\n\
             link.gitlab = \"https://l/global/{{}}\"\n\
             \n\
             [dir.{a}]\n\
             link.github = \"https://g/a/{{}}\"\n\
             link.jira = \"https://j/a/{{}}\"\n\
             \n\
             [dir.{main}]\n\
             link.github = \"https://g/main/{{}}\"\n\
             \n\
             [dir.\"relative/a\"]\n\
             link.github = \"https://g/relative/{{}}\"\n",
            a = key("a"),
            main = key("a/main"),
        );
        let c = parse(&s);
        assert_eq!(c.dirs.len(), 3);
        let links =
            |todo: &str| links_for(&c.link_templates, &c.dirs, &root.join(todo)).into_owned();
        let pairs = |p: &[(&str, &str)]| -> Vec<(String, String)> {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let global = pairs(&[
            ("github", "https://g/global/{}"),
            ("gitlab", "https://l/global/{}"),
        ]);
        assert_eq!(
            links("a/todo.txt"),
            pairs(&[
                ("github", "https://g/a/{}"),
                ("gitlab", "https://l/global/{}"),
                ("jira", "https://j/a/{}"),
            ])
        );
        // A deeper entry overrides `a`'s github and inherits its jira, at
        // any depth below it.
        let main = pairs(&[
            ("github", "https://g/main/{}"),
            ("gitlab", "https://l/global/{}"),
            ("jira", "https://j/a/{}"),
        ]);
        assert_eq!(links("a/main/todo.txt"), main);
        assert_eq!(links("a/main/sub/todo.txt"), main);
        // Whole components: `a` doesn't cover `ab`.
        assert_eq!(links("ab/todo.txt"), global);
        assert_eq!(links("todo.txt"), global);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preference_write_keeps_comments_order_and_unknown_keys() {
        let path = temp_config("preserve");
        let original = "\
# My tuxedo setup
theme = \"Dawn\" # light for daytime

# hide sync noise
hide_keys = [\"uid\", \"sync\"]
future_option = 42
color_mode = 256 # Terminal.app
search_parent_dirs = false
filter.weekly = \"report\"
filter.old = \"stale\"

[future_table]
nested = { a = 1 }
";
        fs::write(&path, original).expect("write");
        let mut c = Config::load_from(&path);
        c.theme = Some("Nord".into());
        c.show_left = Some(false);
        c.search_parent_dirs = Some(true);
        c.filters.retain(|(name, _)| name != "old");
        c.filters.push(("next".into(), "@next".into()));
        c.save_to(&path).expect("save");

        let body = fs::read_to_string(&path).expect("read back");
        assert_eq!(
            body,
            "\
# My tuxedo setup
theme = \"Nord\" # light for daytime

# hide sync noise
hide_keys = [\"uid\", \"sync\"]
future_option = 42
color_mode = 256 # Terminal.app
search_parent_dirs = true
filter.weekly = \"report\"
filter.next = \"@next\"
show_left = false

[future_table]
nested = { a = 1 }
"
        );
        assert_eq!(Config::load_from(&path), c);
        let _ = fs::remove_dir_all(path.parent().expect("temp dir"));
    }

    #[test]
    fn unset_fields_are_removed_on_write() {
        let path = temp_config("remove");
        fs::write(
            &path,
            "hook.after_mutation = \"/bin/h\"\nhook.before_mutation = \"/bin/g\"\nhook.later = 1\nlink.gh = \"https://h/{}\"\nmouse = false\ncolor_mode = \"256\"\nsearch_parent_dirs = true\n",
        )
        .expect("write");
        let mut c = Config::load_from(&path);
        c.hooks.after_mutation = None;
        c.hooks.before_mutation = None;
        c.link_templates.clear();
        c.mouse = None;
        c.color_mode = None;
        c.search_parent_dirs = None;
        c.save_to(&path).expect("save");
        // Unknown `hook.*` keys stay; emptied sections disappear.
        assert_eq!(
            fs::read_to_string(&path).expect("read back"),
            "hook.later = 1\n"
        );
        let _ = fs::remove_dir_all(path.parent().expect("temp dir"));
    }

    #[test]
    fn before_mutation_hook_writes_into_a_hook_table() {
        let path = temp_config("hook-table");
        fs::write(
            &path,
            "theme = \"Nord\"\n\n[hook]\nafter_mutation = \"/bin/a\"\n",
        )
        .expect("write");
        let mut c = Config::load_from(&path);
        assert_eq!(c.hooks.after_mutation, Some(PathBuf::from("/bin/a")));
        c.hooks.before_mutation = Some("/bin/g".into());
        c.save_to(&path).expect("save");
        // The new key joins the existing `[hook]` table.
        assert_eq!(
            fs::read_to_string(&path).expect("read back"),
            "theme = \"Nord\"\n\n[hook]\nafter_mutation = \"/bin/a\"\nbefore_mutation = \"/bin/g\"\n"
        );
        assert_eq!(Config::load_from(&path), c);

        c.hooks.before_mutation = None;
        c.save_to(&path).expect("save again");
        assert_eq!(
            fs::read_to_string(&path).expect("read back"),
            "theme = \"Nord\"\n\n[hook]\nafter_mutation = \"/bin/a\"\n"
        );
        let _ = fs::remove_dir_all(path.parent().expect("temp dir"));
    }

    #[test]
    fn control_characters_round_trip_as_escapes() {
        let c = Config {
            filters: vec![("f".into(), "a\tb\nc\u{1}".into())],
            ..Config::default()
        };
        let out = serialize(&c);
        assert!(out.contains("filter.f = \"a\\tb\\nc\\u0001\"\n"), "{out}");
        assert_eq!(parse(&out).filters, c.filters);
    }
}
