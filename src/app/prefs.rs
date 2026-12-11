use std::borrow::Cow;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::Path;

use super::types::{Density, FilterOrder, FilterSection, GroupBy, Sort};
use crate::app::WeekStart;
use crate::config::{ArchiveAutocomplete, Config, DEFAULT_DATE_FORMAT, DirConfig, StatusMarkers};
use crate::core::filter::Statuses;
use crate::search::SearchMode;
use crate::theme::{self, Theme};

#[derive(Debug, Clone)]
pub struct Layout {
    pub left: bool,
    pub right: bool,
    pub line_num: bool,
    pub task_count: bool,
    pub status_bar: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            left: true,
            right: true,
            line_num: true,
            task_count: true,
            status_bar: true,
        }
    }
}

/// User-tunable preferences persisted to `Config`. Cycle/toggle methods return
/// the flash message for the caller to display, sidestepping any `&mut prefs`
/// + `&mut flash_state` borrow tangle on `App`.
#[derive(Debug, Clone)]
pub struct Prefs {
    theme_idx: usize,
    pub density: Density,
    pub sort: Sort,
    pub group_by: GroupBy,
    pub layout: Layout,
    pub show_done: bool,
    pub show_future: bool,
    pub show_blocked: bool,
    /// Show `due:`/`t:` dates as relative labels. Display only.
    pub relative_dates: bool,
    /// Metadata keys whose `key:value` tokens are hidden from task rows.
    /// Config-only (no in-app toggle); see `Config::hidden_keys`.
    pub hidden_keys: Vec<String>,
    /// done.txt tags offered by `+`/`@` autocomplete. Config-only; see
    /// `Config::include_in_autocomplete`.
    pub include_in_autocomplete: Option<ArchiveAutocomplete>,
    pub week_start: WeekStart,
    /// Whether the create/edit dialog opens the recurrence builder overlay
    /// for `rec:` / `/rec`. Config-only (no in-app toggle); see
    /// `Config::recurrence_builder`.
    pub recurrence_builder: bool,
    /// Global `link.<key>` URL templates for `Ctrl-O`. Config-only (no
    /// in-app toggle); see `Config::link_templates` and
    /// [`Prefs::link_templates_for`], which applies `dirs`.
    pub link_templates: Vec<(String, String)>,
    /// `[dir."<path>"]` overrides; see `Config::dirs`.
    pub dirs: Vec<DirConfig>,
    /// Whether the TUI captures the mouse. Config-only (no in-app toggle);
    /// see `Config::mouse`.
    pub mouse: bool,
    /// Priority letters the `p` key and the dialog's priority chooser cycle
    /// through, in order. Never empty. Config-only (no in-app toggle); see
    /// `Config::priorities`.
    pub priority_presets: Vec<char>,
    /// Bracket status marker coloring. Config-only; see
    /// `Config::status_markers`.
    pub status_markers: StatusMarkers,
    /// Project/context order in the sidebar and pickers. Config-only; see
    /// `Config::filter_order`.
    pub filter_order: FilterOrder,
    /// Filters sidebar section order, always all four sections.
    /// Config-only; see `Config::filter_sections`.
    pub filter_sections: Vec<FilterSection>,
    /// How `/` search, saved filters and their counts match free text.
    /// Config-only; see `Config::search_mode`.
    pub search_mode: SearchMode,
    /// Validated `date_format`; `None` displays ISO dates as stored.
    /// Config-only; see `Config::date_format`.
    pub date_format: Option<String>,
    /// Why the configured `date_format` was rejected, if it was. The
    /// caller surfaces it (flash + stderr); dates fall back to ISO.
    pub date_format_error: Option<String>,
    /// Board columns for `status:`. `order` falls back to
    /// [`DEFAULT_STATUSES`]; values set with the `m` prompt are appended and
    /// saved.
    pub statuses: Statuses,
    /// Column that means "done", linking `x` to the board. Defaults to
    /// `done` only when `statuses` comes from the built-in default.
    pub done_status: Option<String>,
    /// Hash of the config file as [`Prefs::save_to`] last left it, so the
    /// hot-reload watcher can tell its own write from an external edit.
    /// Interior-mutable because saving is logically `&self`.
    saved_hash: Cell<Option<u64>>,
}

/// Board used when the config names no `statuses`.
pub const DEFAULT_STATUSES: [&str; 5] = ["backlog", "todo", "in_progress", "in_review", "done"];

/// Ring used when the config names no usable priority letters.
pub const DEFAULT_PRIORITIES: [char; 3] = ['A', 'B', 'C'];

impl Prefs {
    pub fn from_config(cfg: Config) -> Self {
        let done_status = cfg.effective_done_status();
        let order = if cfg.statuses.is_empty() {
            DEFAULT_STATUSES.map(String::from).to_vec()
        } else {
            cfg.statuses
        };
        let theme_idx = cfg
            .theme
            .as_deref()
            .and_then(|name| theme::all().iter().position(|t| t.name == name))
            .unwrap_or(0);
        let (date_format, date_format_error) = match cfg.date_format {
            Some(f) => match crate::config::validate_date_format(&f) {
                Ok(()) => (Some(f), None),
                Err(e) => (None, Some(format!("{e}; using {DEFAULT_DATE_FORMAT}"))),
            },
            None => (None, None),
        };
        Self {
            theme_idx,
            density: cfg.density.unwrap_or(Density::Comfortable),
            sort: cfg.sort.unwrap_or(Sort::Priority),
            group_by: cfg.group_by.unwrap_or_default(),
            layout: Layout {
                left: cfg.show_left.unwrap_or(true),
                right: cfg.show_right.unwrap_or(true),
                line_num: cfg.show_line_num.unwrap_or(true),
                task_count: cfg.show_task_count.unwrap_or(true),
                status_bar: cfg.show_status_bar.unwrap_or(true),
            },
            show_done: cfg.show_done.unwrap_or(false),
            show_future: cfg.show_future.unwrap_or(false),
            show_blocked: cfg.show_blocked.unwrap_or(true),
            relative_dates: cfg.relative_dates.unwrap_or(false),
            hidden_keys: cfg.hidden_keys,
            include_in_autocomplete: cfg.include_in_autocomplete,
            week_start: cfg.week_start.unwrap_or(WeekStart::Sunday),
            recurrence_builder: cfg.recurrence_builder.unwrap_or(true),
            link_templates: cfg.link_templates,
            dirs: cfg.dirs,
            mouse: cfg.mouse.unwrap_or(true),
            priority_presets: if cfg.priorities.is_empty() {
                DEFAULT_PRIORITIES.to_vec()
            } else {
                cfg.priorities
            },
            status_markers: cfg.status_markers.unwrap_or_default(),
            filter_order: cfg.filter_order.unwrap_or_default(),
            filter_sections: if cfg.filter_sections.is_empty() {
                FilterSection::DEFAULT_ORDER.to_vec()
            } else {
                cfg.filter_sections
            },
            search_mode: cfg.search_mode.unwrap_or_default(),
            date_format,
            date_format_error,
            statuses: Statuses {
                order,
                default: cfg.default_status,
            },
            done_status,
            saved_hash: Cell::new(None),
        }
    }

    /// The `Ctrl-O` link templates for the todo file at `todo`: the global
    /// ones with the matching `dirs` entries applied (see
    /// [`crate::config::links_for`]).
    pub fn link_templates_for(&self, todo: &Path) -> Cow<'_, [(String, String)]> {
        crate::config::links_for(&self.link_templates, &self.dirs, todo)
    }

    /// Append a status the board doesn't know yet as its last configured
    /// column. Returns `false` when it was already configured.
    pub fn add_status(&mut self, status: &str) -> bool {
        if self.statuses.order.iter().any(|s| s == status) {
            return false;
        }
        self.statuses.order.push(status.to_string());
        true
    }

    pub fn theme(&self) -> &'static Theme {
        let all = theme::all();
        all[self.theme_idx % all.len()]
    }

    pub fn theme_idx(&self) -> usize {
        self.theme_idx
    }

    /// Jump directly to a specific theme by index. Used by the screenshot
    /// example to render every theme; production code should call
    /// `cycle_theme` instead so the change persists with a flash message.
    pub fn set_theme_idx(&mut self, idx: usize) {
        self.theme_idx = idx % theme::all().len();
    }

    /// Render an ISO date for display with the configured `date_format`.
    pub fn display_date<'a>(&self, iso: &'a str) -> std::borrow::Cow<'a, str> {
        crate::config::display_date(iso, self.date_format.as_deref())
    }

    pub fn sort_label(&self) -> &'static str {
        self.sort.as_str()
    }

    pub fn cycle_theme(&mut self) -> String {
        self.theme_idx = (self.theme_idx + 1) % theme::all().len();
        format!("theme: {}", self.theme().name)
    }

    pub fn cycle_density(&mut self) -> String {
        self.density = match self.density {
            Density::Compact => Density::Comfortable,
            Density::Comfortable => Density::Cozy,
            Density::Cozy => Density::Compact,
        };
        format!("density: {}", self.density)
    }

    pub fn cycle_sort(&mut self) -> String {
        self.sort = match self.sort {
            Sort::Priority => Sort::Due,
            Sort::Due => Sort::Status,
            Sort::Status => Sort::File,
            Sort::File => Sort::Priority,
        };
        format!("sort: {}", self.sort)
    }

    pub fn toggle_left(&mut self) {
        self.layout.left = !self.layout.left;
    }

    pub fn toggle_right(&mut self) {
        self.layout.right = !self.layout.right;
    }

    pub fn toggle_line_num(&mut self) {
        self.layout.line_num = !self.layout.line_num;
    }

    pub fn toggle_show_done(&mut self) {
        self.show_done = !self.show_done;
    }

    pub fn toggle_show_future(&mut self) {
        self.show_future = !self.show_future;
    }

    pub fn toggle_show_blocked(&mut self) {
        self.show_blocked = !self.show_blocked;
    }

    pub fn toggle_relative_dates(&mut self) {
        self.relative_dates = !self.relative_dates;
    }

    pub fn cycle_week_start(&mut self) -> String {
        self.week_start = match self.week_start {
            WeekStart::Sunday => WeekStart::Monday,
            WeekStart::Monday => WeekStart::Sunday,
        };
        format!("week_start: {}", self.week_start)
    }

    /// Merge preferences into the config at `path`, preserving other fields.
    /// Returns I/O errors for the caller to report.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let mut cfg = Config::load_from(path);
        cfg.theme = Some(self.theme().name.to_string());
        cfg.density = Some(self.density);
        cfg.sort = Some(self.sort);
        cfg.group_by = Some(self.group_by);
        cfg.show_left = Some(self.layout.left);
        cfg.show_right = Some(self.layout.right);
        cfg.show_line_num = Some(self.layout.line_num);
        cfg.show_task_count = Some(self.layout.task_count);
        cfg.show_status_bar = Some(self.layout.status_bar);
        cfg.show_done = Some(self.show_done);
        cfg.show_future = Some(self.show_future);
        cfg.show_blocked = Some(self.show_blocked);
        cfg.relative_dates = Some(self.relative_dates);
        cfg.hidden_keys = self.hidden_keys.clone();
        cfg.week_start = Some(self.week_start);
        // The built-in board stays implicit until it changes. Once written,
        // `done_status` goes with it: an explicit `statuses` line would
        // otherwise drop the implied `done` default on the next load.
        if !cfg.statuses.is_empty() || self.statuses.order != DEFAULT_STATUSES {
            cfg.statuses = self.statuses.order.clone();
            cfg.done_status = self.done_status.clone();
        }
        cfg.save_to(path)?;
        self.record_own_save(path);
        Ok(())
    }

    /// Remember the config file as an in-app write just left it, so the
    /// watcher signal it triggers is recognised by [`Prefs::is_own_save`].
    /// Read back rather than re-serialize: `Config::save_to` edits the
    /// existing document in place, so only the file knows the exact bytes.
    /// A failed read just leaves the next watcher signal to reload.
    pub fn record_own_save(&self, path: &Path) {
        self.saved_hash
            .set(std::fs::read_to_string(path).ok().map(|s| content_hash(&s)));
    }

    /// Whether `on_disk` is exactly what the last in-app config write left,
    /// i.e. a config-watcher signal is our own save echoing back. The reload
    /// still runs (the save merged whatever else was on disk); this only
    /// keeps the save's feedback flash in place of `config reloaded`.
    pub fn is_own_save(&self, on_disk: &str) -> bool {
        self.saved_hash.get() == Some(content_hash(on_disk))
    }

    /// Hand the own-save hash to a rebuilt `Prefs` (see
    /// [`Prefs::set_saved_hash`]) so a config reload keeps recognising the
    /// last in-app write.
    pub fn take_saved_hash(&self) -> Option<u64> {
        self.saved_hash.take()
    }

    pub fn set_saved_hash(&self, hash: Option<u64>) {
        self.saved_hash.set(hash);
    }

    /// Persist to the XDG config path. See [`Prefs::save_to`].
    pub fn save(&self) -> io::Result<()> {
        let path = Config::path()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no config dir"))?;
        self.save_to(&path)
    }
}

fn content_hash(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_default_to_the_builtin_board_with_done() {
        let p = Prefs::from_config(Config::default());
        assert_eq!(p.statuses.order, DEFAULT_STATUSES);
        assert_eq!(p.done_status.as_deref(), Some("done"));
    }

    #[test]
    fn custom_statuses_leave_done_status_unset_unless_given() {
        let cfg = Config {
            statuses: vec!["idea".into(), "shipped".into()],
            ..Config::default()
        };
        assert_eq!(Prefs::from_config(cfg).done_status, None);
    }

    #[test]
    fn added_status_persists_with_done_status() {
        let dir = std::env::temp_dir().join(format!("tuxedo-prefs-status-{}", std::process::id()));
        let path = dir.join("config.toml");
        let mut p = Prefs::from_config(Config::default());
        assert!(p.add_status("blocked"));
        assert!(!p.add_status("blocked"));
        p.save_to(&path).expect("save prefs");
        let reloaded = Prefs::from_config(Config::load_from(&path));
        assert_eq!(
            reloaded.statuses.order.last().map(String::as_str),
            Some("blocked")
        );
        assert_eq!(reloaded.done_status.as_deref(), Some("done"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_date_format_falls_back_to_iso_with_a_warning() {
        let p = Prefs::from_config(Config {
            date_format: Some("%Q".into()),
            ..Config::default()
        });
        assert_eq!(p.date_format, None);
        assert!(
            p.date_format_error
                .as_deref()
                .is_some_and(|e| e.contains("%Q"))
        );
        assert_eq!(p.display_date("2026-05-12"), "2026-05-12");

        let p = Prefs::from_config(Config {
            date_format: Some("%d.%m.%Y".into()),
            ..Config::default()
        });
        assert_eq!(p.date_format_error, None);
        assert_eq!(p.display_date("2026-05-12"), "12.05.2026");
    }

    #[test]
    fn priority_presets_default_when_config_is_silent() {
        let p = Prefs::from_config(Config::default());
        assert_eq!(p.priority_presets, vec!['A', 'B', 'C']);
    }

    #[test]
    fn priority_presets_take_the_configured_ring() {
        let cfg = Config {
            priorities: vec!['A', 'C', 'E'],
            ..Config::default()
        };
        assert_eq!(
            Prefs::from_config(cfg).priority_presets,
            vec!['A', 'C', 'E']
        );
    }

    #[test]
    fn priority_presets_fall_back_when_every_entry_was_invalid() {
        // `Config` parsing drops unusable entries, so an all-invalid line
        // reaches `Prefs` as an empty vec rather than as junk.
        let cfg = Config {
            priorities: Vec::new(),
            ..Config::default()
        };
        assert_eq!(
            Prefs::from_config(cfg).priority_presets,
            vec!['A', 'B', 'C']
        );
    }

    #[test]
    fn relative_dates_default_off_and_toggle_persists() {
        let mut p = Prefs::from_config(Config::default());
        assert!(!p.relative_dates);
        p.toggle_relative_dates();
        let path =
            std::env::temp_dir().join(format!("tuxedo-relative-dates-{}.toml", std::process::id()));
        p.save_to(&path).expect("save prefs");
        let loaded = Config::load_from(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(loaded.relative_dates, Some(true));
        assert!(Prefs::from_config(loaded).relative_dates);
    }

    #[test]
    fn own_save_is_recognised_until_the_file_changes() {
        let p = Prefs::from_config(Config::default());
        assert!(!p.is_own_save(""), "nothing saved yet");
        let path =
            std::env::temp_dir().join(format!("tuxedo-own-save-{}.toml", std::process::id()));
        std::fs::write(&path, "# mine\nmouse = false\n").expect("seed config");
        p.save_to(&path).expect("save prefs");
        let written = std::fs::read_to_string(&path).expect("read back");
        let _ = std::fs::remove_file(&path);
        assert!(p.is_own_save(&written));
        assert!(!p.is_own_save(&format!("{written}theme = \"x\"\n")));
    }
}
