use core::fmt;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::mpsc::{Receiver, TryRecvError};

use ratatui::layout::Rect;

use crate::config::Config;
use crate::core::Store;
use crate::core::outcome::{DrainReport, Reconcile};
use crate::note;
use crate::serve::{self, ShareInfo};
use crate::theme::{self, Theme};
use crate::todo::Task;

mod autocomplete;
mod bulk;
mod calendar;
mod chord;
mod count;
mod draft;
mod draft_overlay;
mod flash;
mod mutations;
pub mod palette;
mod picker;
mod prefs;
mod repeat;
mod saved;
mod selection;
mod types;
mod visibility;

#[cfg(test)]
mod grouping_tests;
#[cfg(test)]
mod rewrite_tests;
#[cfg(test)]
mod subtask_tests;
#[cfg(test)]
pub(crate) mod test_support;

pub use crate::core::Archive;
pub use crate::core::History;
pub use crate::core::filter::{ListDueBucket, ordered_unique};
pub use autocomplete::{ActiveToken, AutocompleteTarget, TokenKind, active_token};
pub use calendar::{last_of_month, month_grid};
pub use chord::Chord;
pub use count::Count;
pub use draft::{DialogInputMode, DraftCursor, DraftState};
pub use draft_overlay::{
    BuilderField, CalendarState, CalendarTarget, DraftOverlay, OverlayKind, PriorityChooserState,
    REC_UNIT_ORDER, RecurrenceBuilderState, SLASH_ENTRIES, SlashEntry, SlashKind, SlashMenuState,
    format_rec_value, recurrence_next_preview,
};
pub use flash::Flash;
pub use palette::CommandPaletteState;
pub use prefs::{Layout, Prefs};
pub use selection::Selection;
pub use types::{
    AUTOCOMPLETE_CAP, AddOutcome, Density, FLASH_TTL, Filter, FilterOrder, FilterSection,
    FilterTarget, GroupBy, Mode, SavedFilter, Sort, UNDO_LIMIT, View,
};
pub use visibility::{GroupKey, Row, TreePos};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeekStart {
    Sunday,
    Monday,
}

impl WeekStart {
    pub fn as_str(self) -> &'static str {
        match self {
            WeekStart::Sunday => "sunday",
            WeekStart::Monday => "monday",
        }
    }
}

impl fmt::Display for WeekStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WeekStart {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "sunday" => Ok(WeekStart::Sunday),
            "monday" => Ok(WeekStart::Monday),
            _ => Err(()),
        }
    }
}

pub struct App {
    /// The headless durable store: tasks, archive, history, persistence, and
    /// `today`. Mutate via the methods on `App` (which map store outcomes to
    /// flash messages and refresh the visible cache); read via `tasks()`,
    /// `archive()`, `task_raw()`, etc.
    pub(crate) store: Store,
    /// Wall-clock `HH:MM` used to flag timed `due:` values as overdue once
    /// their time passes. Starts at `00:00`; the run loop keeps it current
    /// via [`App::refresh_now_time`].
    now_time: String,
    /// Crate-private: writing here would not invalidate `visible_cache`.
    /// Read via `view()`; mutate via `set_view()`.
    pub(crate) view: View,
    pub mode: Mode,
    pub prefs: Prefs,
    pub cursor: usize,
    /// Per-view saved cursor, indexed by `View::idx()`. `set_view` snapshots
    /// the outgoing view's cursor here and restores the incoming view's, so
    /// each view remembers where the user last was.
    pub(crate) view_cursor: [usize; 3],
    /// Crate-private: same reason as `view` — `visible_cache` would drift.
    /// Read via `filter()`; mutate via `set_search`/`set_project`/etc.
    pub(crate) filter: Filter,
    /// The inactive view's filter. List and Archive keep separate filters
    /// (`set_view` swaps this with `filter`), so filtering done.txt never
    /// clobbers the list filter and vice versa.
    inactive_filter: Filter,
    pub draft: DraftState,
    pub selection: Selection,
    flash_state: Flash,
    pub chord: Chord,
    pub count: Count,
    /// Bindings shared by input dispatch and action guidance.
    pub keybinds: crate::keybinds::KeyBindings,
    pub file_path: PathBuf,
    /// Config path set by the binary, shared by preference saves, reloads and
    /// the settings display. `None` uses the XDG default for preference saves.
    pub config_path: Option<PathBuf>,
    pub should_quit: bool,
    visible_cache: Vec<usize>,
    /// Parallel to `visible_cache`: `visible_groups[i]` is the group key for
    /// the row at `visible_cache[i]`. `GroupKey::None` for List under
    /// `Sort::File`; priority/due bucket keys under other List sorts; date
    /// keys for Archive. Renderers read this to draw section headers.
    visible_groups: Vec<crate::app::visibility::GroupKey>,
    /// Parallel to `visible_cache`: `visible_blocked[i]` is true when the row
    /// is blocked by an undone `p:` child. Always false in Archive.
    visible_blocked: Vec<bool>,
    /// Parallel to `visible_cache`: where each row sits in the subtask tree.
    visible_tree: Vec<visibility::TreePos>,
    /// Cursor stops in display order: every visible task, except that a
    /// collapsed group contributes a single folded row instead of its tasks.
    /// Without collapsed groups this mirrors `visible_cache` one-to-one.
    rows: Vec<visibility::Row>,
    /// Groups folded with `za`, valid for the grouping in `collapsed_under`.
    collapsed: Vec<visibility::GroupKey>,
    /// Effective grouping the collapsed set was recorded under; a different
    /// grouping has different groups, so the set is dropped when it changes.
    collapsed_under: GroupBy,
    /// `id:` values of parents whose subtasks are folded with `za`. Keyed by
    /// id rather than index so a fold survives edits that shift lines.
    collapsed_parents: Vec<String>,
    /// Highlighted row in the `fg` grouping picker.
    pub grouping_pick_idx: usize,
    /// Mode to return to when the grouping picker closes (Normal or Settings).
    grouping_pick_prior: Mode,
    /// Links offered by the `Ctrl-O` picker, in token order. Empty outside
    /// `Mode::PickLink`.
    pub(crate) link_pick: Vec<crate::link::Link>,
    /// Highlighted row in the `Ctrl-O` link picker.
    pub(crate) link_pick_idx: usize,
    /// Mode to return to when the link picker closes (Normal or Visual).
    link_pick_prior: Mode,
    /// Latest known release tag, populated asynchronously by the update
    /// checker. `None` while we haven't heard back (or the check is disabled,
    /// e.g. in tests). The UI compares this against `CARGO_PKG_VERSION` to
    /// decide whether to surface an "update available" hint.
    pub(crate) latest_version: Option<String>,
    /// Receiver for the background update check. Drained each tick; cleared
    /// once a result has been received or the sender hung up.
    update_check: Option<Receiver<Option<String>>>,
    /// User-named saved searches, loaded from config at startup and
    /// upserted via `fs`. Recalled with the `ff` picker.
    pub saved_filters: Vec<SavedFilter>,
    /// The search string that was active when the `ff` picker opened, so
    /// cancelling (`Esc`) restores it instead of leaving the previewed
    /// filter applied. `None` outside `Mode::PickSavedFilter`.
    saved_pick_restore: Option<String>,
    /// Index into `saved_filters` of the row the `ff` picker currently
    /// previews. Tracked explicitly rather than re-derived from
    /// `filter.search` so duplicate queries don't strand j/k. Only
    /// meaningful while `Mode::PickSavedFilter`; re-seeded on each open.
    saved_pick_idx: usize,
    /// Values pinned with `space` in the `fp`/`fc` picker; they stay in the
    /// filter while j/k move the previewed value. Empty outside the pickers.
    pick_pinned: Vec<String>,
    /// Value the `fp`/`fc` picker currently previews (and `r` renames).
    pick_current: Option<String>,
    /// Mode a `+`/`c`/`#` prompt returns to on Enter/Esc, so a prompt opened
    /// from Visual applies to the selection and keeps Visual on cancel.
    prompt_prior: Mode,
    pub command_palette: CommandPaletteState,
    /// Vertical scroll offset (rows from the top of the line list) for each
    /// view, keyed by `View::idx()`. Updated at render time via `Cell` so the
    /// renderer can keep the cursor row visible without taking `&mut self`.
    pub(crate) view_scroll: [Cell<u16>; 3],
    /// Screen rect of the last-rendered task-list body for the view at
    /// `View::idx()`. Set at render time via `Cell` (same pattern as
    /// `view_scroll`) so a later mouse click can be tested against where
    /// rows actually landed on screen.
    pub(crate) view_body_rect: [Cell<Rect>; 3],
    /// Sparse `(rendered line, cursor index)` pairs recorded for the last
    /// render of each view, keyed by `View::idx()`. Only lines that are
    /// task rows appear — blank/group-header lines are absent. Mouse click
    /// handling looks up the clicked line here to find which task it hit.
    pub(crate) view_row_index: [RefCell<Vec<(usize, usize)>>; 3],
    /// Screen rect of the last-rendered left sidebar (filters list), for
    /// mapping a click back to the project/context row it landed on.
    pub(crate) filters_rect: Cell<Rect>,
    /// Sparse `(rendered line, target)` pairs for the sidebar's filter rows
    /// — only project/context row lines appear. The sidebar doesn't scroll,
    /// so a line index is directly a row offset from `filters_rect.y`.
    pub(crate) filters_row_index: RefCell<Vec<(usize, FilterTarget)>>,
    /// Screen rect of the last-rendered detail pane (right sidebar).
    pub(crate) detail_rect: Cell<Rect>,
    /// `(line, col_start, col_end, target)` for each `+project`/`@context`
    /// token in the detail pane's last render, so a click on the token text
    /// (not just its row) can be resolved back to a filter target.
    pub(crate) detail_token_index: RefCell<Vec<(usize, u16, u16, FilterTarget)>>,
    /// First visible row of the help overlay; see [`App::help_scroll`].
    /// A `Cell` because the renderer clamps it to the content height.
    help_scroll: Cell<u16>,
    /// Width of the add/edit dialog's wrapped input at the last render, so
    /// `↑`/`↓` move between the rows on screen. 0 before the first render.
    pub dialog_input_w: Cell<u16>,
    /// The capture server the share overlay shows. `None` until the first
    /// time the user presses `s` (or invokes "show capture QR" from the
    /// palette).
    share: Option<Share>,
    /// Base directory used by note actions. Relative `note:<path>` tokens are
    /// resolved under this directory, and generated notes are created below it.
    pub(crate) notes_dir: PathBuf,
    /// Path queued for opening in the user's editor after the TUI temporarily
    /// restores the terminal. Set by OpenNote and drained by the run loop.
    pending_editor_path: Option<PathBuf>,
    /// URL queued for the system opener (`open` / `xdg-open` / `start`).
    /// Set by `Ctrl-O` and drained by the run loop.
    pending_link: Option<String>,
    /// Task index and raw text queued for editing in $EDITOR. Set by
    /// `LaunchEditor` and drained by the run loop after terminal restore.
    pending_editor_task: Option<(usize, String)>,
    /// Theme index captured when the theme picker opened, so cancel
    /// can restore it.
    theme_pick_orig: usize,
    /// Day selected in the calendar view. Starts on today and survives
    /// switching views, so returning from an Enter-filtered list lands on
    /// the same day.
    calendar_day: chrono::NaiveDate,
    /// Last change `.` replays; `None` until a repeatable change is made.
    last_change: Option<repeat::Repeatable>,
    /// Left-pane project/context/saved-filter counts, cached between frames;
    /// `recompute_visible` invalidates it. See `visibility::SidebarCounts`.
    pub(crate) sidebar_counts: visibility::SidebarCounts,
}

impl App {
    /// Construct an App whose archive is the sibling `done.txt` of `file_path`.
    pub fn new(file_path: PathBuf, body: String, today: String, cfg: Config) -> Self {
        let store = Store::new(file_path.clone(), body, today);
        Self::from_store(store, file_path, cfg)
    }

    /// Like [`App::new`] but with an explicit `done.txt` path (e.g. `DONE_FILE`).
    pub fn new_with_done(
        file_path: PathBuf,
        done_path: PathBuf,
        body: String,
        today: String,
        cfg: Config,
    ) -> Self {
        let store = Store::new_with_done(file_path.clone(), done_path, body, today);
        Self::from_store(store, file_path, cfg)
    }

    fn from_store(mut store: Store, file_path: PathBuf, cfg: Config) -> Self {
        // Read saved filters before `cfg` is moved into `Prefs::from_config`.
        let note_dir = note::notes_dir_from_config(cfg.notes_dir.as_deref());
        store.set_hooks(cfg.hooks.clone());
        store.set_complete_parent_with_subtasks(cfg.complete_parent_with_subtasks.unwrap_or(false));
        store.set_track_updated(cfg.track_updated.unwrap_or(false));
        let saved_filters = cfg
            .filters
            .iter()
            .map(|(name, query)| SavedFilter {
                name: name.clone(),
                query: query.clone(),
            })
            .collect();
        let calendar_day =
            chrono::NaiveDate::parse_from_str(store.today(), "%Y-%m-%d").unwrap_or_default();
        let mut app = Self {
            store,
            now_time: "00:00".to_string(),
            view: View::List,
            mode: Mode::Normal,
            prefs: Prefs::from_config(cfg),
            cursor: 0,
            view_cursor: [0; 3],
            filter: Filter::default(),
            inactive_filter: Filter::default(),
            draft: DraftState::default(),
            selection: Selection::default(),
            flash_state: Flash::default(),
            chord: Chord::default(),
            count: Count::default(),
            keybinds: crate::keybinds::KeyBindings::default(),
            file_path,
            config_path: None,
            should_quit: false,
            visible_cache: Vec::new(),
            visible_groups: Vec::new(),
            visible_blocked: Vec::new(),
            visible_tree: Vec::new(),
            rows: Vec::new(),
            collapsed: Vec::new(),
            collapsed_under: GroupBy::None,
            collapsed_parents: Vec::new(),
            grouping_pick_idx: 0,
            grouping_pick_prior: Mode::Normal,
            link_pick: Vec::new(),
            link_pick_idx: 0,
            link_pick_prior: Mode::Normal,
            latest_version: None,
            update_check: None,
            saved_filters,
            saved_pick_restore: None,
            saved_pick_idx: 0,
            pick_pinned: Vec::new(),
            pick_current: None,
            prompt_prior: Mode::Normal,
            command_palette: CommandPaletteState::default(),
            view_scroll: std::array::from_fn(|_| Cell::new(0)),
            view_body_rect: std::array::from_fn(|_| Cell::new(Rect::default())),
            view_row_index: std::array::from_fn(|_| RefCell::new(Vec::new())),
            filters_rect: Cell::new(Rect::default()),
            filters_row_index: RefCell::new(Vec::new()),
            detail_rect: Cell::new(Rect::default()),
            detail_token_index: RefCell::new(Vec::new()),
            help_scroll: Cell::new(0),
            dialog_input_w: Cell::new(0),
            share: None,
            notes_dir: note_dir,
            pending_editor_path: None,
            pending_link: None,
            pending_editor_task: None,
            theme_pick_orig: 0,
            calendar_day,
            last_change: None,
            sidebar_counts: Default::default(),
        };
        app.recompute_visible();
        app
    }

    /// Rebind the App to a different on-disk file at runtime, replacing the
    /// store (tasks, archive, history, external-change baseline) with a fresh
    /// one for `file_path`/`done_path` loaded from `body`. Prefs, saved
    /// filters, theme, and config live on `App` and are left intact. Used by
    /// the first-run welcome prompt to swap from the placeholder file to the
    /// chosen one. Resets the cursor and recomputes the visible cache.
    pub fn open_file(&mut self, file_path: PathBuf, done_path: PathBuf, body: String) {
        let today = self.store.today().to_string();
        let hooks = self.store.hooks();
        let track_updated = self.store.track_updated();
        let complete_parents = self.store.complete_parent_with_subtasks();
        self.store = Store::new_with_done(file_path.clone(), done_path, body, today);
        self.store.set_hooks(hooks);
        self.store.set_track_updated(track_updated);
        self.store
            .set_complete_parent_with_subtasks(complete_parents);
        self.file_path = file_path;
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Show the capture server, binding one on demand.
    ///
    /// When a background `tuxedo serve` is capturing into this file, show
    /// its QR instead of binding a second server. That server can stop at
    /// any time, so it's looked up again on every call; once it's gone the
    /// TUI binds its own via [`serve::start_with_config`] (persisted token +
    /// port, OS-assigned fallback) and writes both back to config so phone
    /// bookmarks survive across sessions. The TUI's own server lives as long
    /// as the process, so it's reused as is.
    pub fn ensure_share_started(&mut self) -> Result<&ShareInfo, String> {
        self.ensure_share_with(serve::daemon::share_for, Self::start_own_share)
    }

    /// [`App::ensure_share_started`] with the background-server lookup and
    /// the in-process bind injected, so tests need no network.
    fn ensure_share_with(
        &mut self,
        background: impl FnOnce(&Path) -> Option<ShareInfo>,
        start: impl FnOnce(&mut Self) -> Result<ShareInfo, String>,
    ) -> Result<&ShareInfo, String> {
        if !matches!(self.share, Some(Share::Own(_))) {
            let share = match background(&self.file_path) {
                Some(info) => Share::Background(info),
                None => {
                    self.share = None;
                    Share::Own(start(self)?)
                }
            };
            self.share = Some(share);
        }
        Ok(self
            .share_info()
            .expect("share is Some after the bind branch"))
    }

    fn start_own_share(&mut self) -> Result<ShareInfo, String> {
        let info =
            serve::start_with_config(self.file_path.clone()).map_err(|e| format!("{e:#}"))?;
        // `persist` keeps an already configured port, so this reads the
        // user's own `share_port` whichever side of it runs.
        if let Some(notice) = serve::port_fallback_notice(&info) {
            self.flash(notice);
        }
        match serve::persist(&info) {
            Ok(()) => self.note_own_config_write(),
            Err(e) => self.flash(format!("share config save failed: {e}")),
        }
        Ok(info)
    }

    pub fn share_info(&self) -> Option<&ShareInfo> {
        match self.share.as_ref()? {
            Share::Background(info) | Share::Own(info) => Some(info),
        }
    }

    /// Install the receiver from [`update::spawn_check`](crate::update::spawn_check).
    /// `main` calls this; tests leave it unset so the App stays inert and
    /// doesn't spawn network work as a side effect of construction.
    pub fn set_update_check(&mut self, rx: Receiver<Option<String>>) {
        self.update_check = Some(rx);
    }

    /// Drain the update-check receiver. Returns `true` if a new latest
    /// version was just received — callers use this to trigger a redraw so
    /// the status bar can paint the indicator on the next frame.
    pub fn poll_update_check(&mut self) -> bool {
        let Some(rx) = &self.update_check else {
            return false;
        };
        match rx.try_recv() {
            Ok(maybe_tag) => {
                self.latest_version = maybe_tag;
                self.update_check = None;
                self.latest_version.is_some()
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.update_check = None;
                false
            }
        }
    }

    /// Returns the latest known release tag *if* it is strictly newer than
    /// the running binary. The status bar uses this to decide whether to
    /// draw an "update available" hint.
    pub fn update_available(&self) -> Option<&str> {
        let latest = self.latest_version.as_deref()?;
        if crate::update::is_newer(latest, env!("CARGO_PKG_VERSION")) {
            Some(latest)
        } else {
            None
        }
    }

    pub fn theme(&self) -> &'static Theme {
        self.prefs.theme()
    }

    /// Mode the rest of the UI should react to. While the command palette is
    /// open, the underlying list/sidebars should keep rendering as if the
    /// user were still in the mode they came from — otherwise opening the
    /// palette mid-Visual hides the multi-select checkboxes and similar
    /// mode-driven affordances.
    pub fn effective_mode(&self) -> Mode {
        match self.mode {
            Mode::CommandPalette => self.command_palette.prior().unwrap_or(self.mode),
            m => m,
        }
    }

    pub fn sort_label(&self) -> &'static str {
        self.prefs.sort_label()
    }

    /// Save preferences to `config_path` or the XDG default; flash any error.
    pub fn save_prefs(&mut self) {
        let result = match &self.config_path {
            Some(path) => self.prefs.save_to(path),
            None => self.prefs.save(),
        };
        if let Err(e) = result {
            self.flash(format!("config save failed: {e}"));
        }
    }

    /// Record a `Config::save` made outside [`App::save_prefs`] (saved
    /// filters, share token/port) so its watcher echo keeps the feedback
    /// flash instead of `config reloaded`. `Config::save` writes
    /// `Config::path()`, so that is the file recorded; [`Prefs::save_to`]
    /// records its own destination.
    fn note_own_config_write(&self) {
        if let Some(path) = Config::path() {
            self.prefs.record_own_save(&path);
        }
    }

    pub fn cycle_theme(&mut self) {
        let msg = self.prefs.cycle_theme();
        self.flash(msg);
        self.save_prefs();
    }

    /// Enter theme picker mode. Snapshot the current theme index so
    /// cancel can restore it. j/k/T live-previews; Enter accepts; Esc
    /// reverts.
    pub fn enter_pick_theme(&mut self) {
        self.theme_pick_orig = self.prefs.theme_idx();
        self.mode = Mode::PickTheme;
    }

    /// Step through themes in `forward` (true = next) direction with
    /// wrap-around. The theme is applied immediately for live preview.
    pub fn pick_theme_step(&mut self, forward: bool) {
        let all = theme::all();
        let len = all.len();
        if len <= 1 {
            return;
        }
        let cur = self.prefs.theme_idx();
        let next = if forward {
            (cur + 1) % len
        } else {
            (cur + len - 1) % len
        };
        self.prefs.set_theme_idx(next);
    }

    /// Accept the previewed theme and persist to config.
    pub fn pick_theme_accept(&mut self) {
        self.mode = Mode::Normal;
        self.save_prefs();
        self.flash(format!("theme: {}", self.theme().name));
    }

    /// Cancel the picker and restore the theme that was active when
    /// the picker opened.
    pub fn pick_theme_cancel(&mut self) {
        self.prefs.set_theme_idx(self.theme_pick_orig);
        self.mode = Mode::Normal;
    }

    pub fn cycle_density(&mut self) {
        let msg = self.prefs.cycle_density();
        self.flash(msg);
        self.save_prefs();
    }

    pub fn cycle_sort(&mut self) {
        let msg = self.prefs.cycle_sort();
        self.flash(msg);
        self.recompute_visible();
        self.save_prefs();
    }

    /// Read-only view of the parsed task list. Mutations go through
    /// dedicated methods so history/persist/visible-cache stay coherent.
    pub fn tasks(&self) -> &[Task] {
        self.store.tasks()
    }

    /// Task source of the active view: `archive().tasks()` in Archive view,
    /// `tasks()` otherwise. `cur_abs()` and the filter apply to this slice.
    pub fn view_tasks(&self) -> &[Task] {
        match self.view {
            View::Archive => self.store.archive().tasks(),
            View::List | View::Calendar => self.store.tasks(),
        }
    }

    /// Projects or contexts of the active view with counts, ordered like the
    /// sidebar (`filter_order`): open tasks in List (and Calendar) view,
    /// every done.txt task in Archive view.
    pub fn view_tag_counts(&self, pick: fn(&Task) -> &Vec<String>) -> Vec<(String, usize)> {
        let order = self.prefs.filter_order;
        match self.view {
            View::Archive => {
                crate::core::filter::count_ordered(self.store.archive().tasks(), order, pick)
            }
            View::List | View::Calendar => ordered_unique(self.store.tasks(), order, pick),
        }
    }

    /// Literal `status:` values of the active view with counts, in board
    /// order: open tasks in List (and Calendar) view, every done.txt task in
    /// Archive view. Feeds the STATUSES sidebar and the `fm` picker.
    pub fn view_status_counts(&self) -> Vec<(&str, usize)> {
        let statuses = &self.prefs.statuses;
        match self.view {
            View::Archive => statuses.counts(self.store.archive().tasks()),
            View::List | View::Calendar => {
                statuses.counts(self.store.tasks().iter().filter(|t| !t.done))
            }
        }
    }

    /// Read-only view of the archived (`done.txt`) tasks.
    pub fn archive(&self) -> &Archive {
        self.store.archive()
    }

    /// The cached "today" (ISO `YYYY-MM-DD`) the store resolves dates against.
    pub fn today(&self) -> &str {
        self.store.today()
    }

    /// A `YYYY-MM-DD` day as task rows show it: the relative label when
    /// relative dates are on and it is near, else the configured
    /// `date_format` (ISO when unset).
    pub fn display_day(&self, date: &str) -> String {
        crate::ui::task_row::format_due(
            date,
            None,
            self.today(),
            self.prefs.relative_dates,
            self.prefs.date_format.as_deref(),
        )
        .unwrap_or_else(|| date.to_string())
    }

    /// The cached wall-clock time (`HH:MM`) rows use to flag timed dues.
    pub fn now_time(&self) -> &str {
        &self.now_time
    }

    /// Update the cached wall-clock time. Returns `true` iff it changed, so
    /// the caller redraws (at most once a minute).
    pub fn refresh_now_time(&mut self, now: String) -> bool {
        if self.now_time == now {
            return false;
        }
        self.now_time = now;
        true
    }

    pub fn queue_editor_path(&mut self, path: PathBuf) {
        self.pending_editor_path = Some(path);
    }

    /// First visible row of the help overlay. The renderer clamps it to the
    /// content, so key handlers may overshoot (e.g. `G` sets `u16::MAX`).
    pub fn help_scroll(&self) -> u16 {
        self.help_scroll.get()
    }

    pub fn set_help_scroll(&self, row: u16) {
        self.help_scroll.set(row);
    }

    pub fn queue_link(&mut self, url: String) {
        self.pending_link = Some(url);
    }

    pub fn notes_dir(&self) -> &PathBuf {
        &self.notes_dir
    }

    pub fn take_pending_editor_path(&mut self) -> Option<PathBuf> {
        self.pending_editor_path.take()
    }

    pub fn take_pending_link(&mut self) -> Option<String> {
        self.pending_link.take()
    }

    pub fn start_editor_edit(&mut self, idx: usize, raw: String) {
        self.pending_editor_task = Some((idx, raw));
    }

    pub fn take_pending_editor_task(&mut self) -> Option<(usize, String)> {
        self.pending_editor_task.take()
    }

    /// True when at least one task is marked done. Used by the binary to
    /// decide whether `A` archives or just toggles the archive view.
    pub fn has_completed_tasks(&self) -> bool {
        self.store.has_completed()
    }

    /// Cloned `raw` for the task at `abs`, or `None` if out of range.
    /// Returning an owned `String` so the caller can hold it across `&mut self`
    /// calls (the common shape for "load draft from current task").
    pub fn task_raw(&self, abs: usize) -> Option<String> {
        self.store.task_raw(abs)
    }

    /// Task under the cursor, resolved against the active view's source:
    /// `archive.tasks()` in Archive view, `tasks` otherwise.
    pub fn cur_task(&self) -> Option<&Task> {
        self.view_tasks().get(self.cur_abs()?)
    }

    /// Pump archive state (startup loader + external `done.txt` edits). Returns
    /// true when the visible archive changed, so the caller redraws. Refreshes
    /// the visible cache when the Archive view is active.
    pub fn poll_archive(&mut self) -> bool {
        let changed = self.store.poll_archive();
        if changed && matches!(self.view, View::Archive) {
            self.recompute_visible();
            self.clamp_cursor();
        }
        changed
    }

    /// Index of the task under the cursor *into `self.tasks`*. Returns `None`
    /// in Archive view because the cursor there points into `archive.tasks()`.
    /// Use this — not `cur_abs()` — for any write that mutates `self.tasks`.
    pub fn cur_task_index_in_tasks(&self) -> Option<usize> {
        if matches!(self.view, View::Archive) {
            return None;
        }
        self.cur_abs()
    }

    /// Read-only view of the active filter.
    pub fn filter(&self) -> &Filter {
        &self.filter
    }

    /// Active top-level view (List/Archive).
    pub fn view(&self) -> View {
        self.view
    }

    /// Map a terminal cell to the visible-list cursor index it landed on,
    /// using the body rect and line map captured during the current view's
    /// last render. `None` when the cell falls outside the list body or on a
    /// blank/group-header line.
    pub fn row_at(&self, col: u16, row: u16) -> Option<usize> {
        let idx = self.view.idx();
        let rect = self.view_body_rect[idx].get();
        if col < rect.x || col >= rect.x + rect.width || row < rect.y || row >= rect.y + rect.height
        {
            return None;
        }
        let scroll = self.view_scroll[idx].get() as usize;
        let line = scroll + (row - rect.y) as usize;
        self.view_row_index[idx]
            .borrow()
            .iter()
            .find(|&&(l, _)| l == line)
            .map(|&(_, i)| i)
    }

    /// Map a terminal cell to the project/context row it landed on in the
    /// left sidebar's filter list, using the rect and line map captured
    /// during the sidebar's last render. `None` outside the sidebar body or
    /// on a non-row line (section header, blank, hint).
    pub fn filter_target_at(&self, col: u16, row: u16) -> Option<FilterTarget> {
        let rect = self.filters_rect.get();
        if col < rect.x || col >= rect.x + rect.width || row < rect.y || row >= rect.y + rect.height
        {
            return None;
        }
        // The sidebar renders as one unscrolled Paragraph, so the line index
        // is just the row offset from the rect's top.
        let line = (row - rect.y) as usize;
        self.filters_row_index
            .borrow()
            .iter()
            .find(|(l, _)| *l == line)
            .map(|(_, target)| target.clone())
    }

    /// Map a terminal cell to the `+project`/`@context` token it landed on
    /// in the detail pane, using the token map captured during the pane's
    /// last render. `None` outside the pane or between/outside token spans.
    pub fn detail_target_at(&self, col: u16, row: u16) -> Option<FilterTarget> {
        let rect = self.detail_rect.get();
        if col < rect.x || col >= rect.x + rect.width || row < rect.y || row >= rect.y + rect.height
        {
            return None;
        }
        let line = (row - rect.y) as usize;
        let rel_col = col - rect.x;
        self.detail_token_index
            .borrow()
            .iter()
            .find(|(l, start, end, _)| *l == line && rel_col >= *start && rel_col < *end)
            .map(|(_, _, _, target)| target.clone())
    }

    /// Screen rect of the last-rendered detail pane, if it was on screen.
    pub fn detail_rect(&self) -> Rect {
        self.detail_rect.get()
    }

    /// Add `target` to the active project/context/status filter, or remove
    /// it when it's already selected. The toggle behind both sidebar and
    /// detail-pane filter clicks; several projects (or contexts, or statuses)
    /// can be active at once.
    pub fn toggle_filter_target(&mut self, target: FilterTarget) {
        let (selected, name) = match target {
            FilterTarget::Project(name) => (&mut self.filter.projects, name),
            FilterTarget::Context(name) => (&mut self.filter.contexts, name),
            FilterTarget::Status(name) => (&mut self.filter.statuses, name),
        };
        match selected.iter().position(|n| *n == name) {
            Some(i) => {
                selected.remove(i);
            }
            None => selected.push(name),
        }
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Switch top-level view. Recomputes the cache so the next frame reflects
    /// the change, snapshots the outgoing view's cursor, and restores the
    /// incoming view's saved cursor (clamped to the new visible length).
    pub fn set_view(&mut self, view: View) {
        if self.view == view {
            return;
        }
        self.view_cursor[self.view.idx()] = self.cursor;
        // The archive keeps its own filter; the list and calendar share one.
        if (self.view == View::Archive) != (view == View::Archive) {
            std::mem::swap(&mut self.filter, &mut self.inactive_filter);
        }
        self.view = view;
        self.recompute_visible();
        self.cursor = self.view_cursor[view.idx()];
        self.clamp_cursor();
    }

    /// Set the search-filter text. Cursor resets and the cache is recomputed.
    /// Typing into the search prompt calls this on every keystroke.
    pub fn set_search(&mut self, search: String) {
        self.filter.search = search;
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Clear just the search component of the filter.
    pub fn clear_search(&mut self) {
        if self.filter.search.is_empty() {
            return;
        }
        self.filter.search.clear();
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Replace the project filter with `project`. `None` removes it.
    pub fn set_project_filter(&mut self, project: Option<String>) {
        self.filter.projects = project.into_iter().collect();
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Replace the context filter with `context`. `None` removes it.
    pub fn set_context_filter(&mut self, context: Option<String>) {
        self.filter.contexts = context.into_iter().collect();
        self.cursor = 0;
        self.recompute_visible();
    }

    /// Update the cached "today" string. When it changes, the visible cache
    /// is recomputed so threshold-hidden tasks become visible the moment the
    /// wall clock crosses midnight (without requiring an app restart).
    /// Returns `true` iff the date actually advanced — callers use this to
    /// trigger a redraw.
    pub fn refresh_today(&mut self, now: String) -> bool {
        if self.store.set_today(now) {
            self.recompute_visible();
            true
        } else {
            false
        }
    }

    /// Drop every filter component (project + context + search).
    pub fn clear_filter(&mut self) {
        if !self.filter.has_any() {
            return;
        }
        self.filter.clear();
        self.cursor = 0;
        self.recompute_visible();
    }

    // ---- shared helpers for the mutation wrappers -----------------------

    /// After a successful mutation that returned an absolute task index,
    /// rebuild the visible cache and move the cursor to follow that task.
    pub(crate) fn after_mutation(&mut self, follow_abs: usize) {
        self.recompute_visible();
        self.follow_cursor(follow_abs);
    }

    /// Handle a store reconcile that reloaded the file from disk: reset
    /// transient input state and refresh the view, matching the old
    /// `apply_external_state` behavior. An open edit or add-subtask dialog
    /// follows its task to its new line when that line is still there,
    /// unchanged and unique; otherwise the draft is kept but marked stale.
    pub(crate) fn on_reload(&mut self) {
        self.after_rewrite("file changed on disk — reloaded", true);
    }

    /// Re-point index-holding UI state after the store replaced its task
    /// list (a disk reload or an adopted hook rewrite), since any index may
    /// now name a different task. The selection is dropped; an open edit or
    /// add-subtask dialog follows its task (see [`Selection::retarget`]) or
    /// is marked stale; a `+`/`c`/`#`/`m` prompt or the `r` calendar opened
    /// from Visual for that selection is closed, so its Enter can't land on
    /// the cursor task or on nothing instead. `reason` names the rewrite in
    /// the flash; with `announce` unset it's only flashed alongside a closed
    /// prompt or calendar.
    fn after_rewrite(&mut self, reason: &str, announce: bool) {
        let had_selection = !self.selection.is_empty();
        self.selection.clear();
        if self.mode == Mode::Insert
            && (self.selection.editing().is_some() || self.selection.subtask_of().is_some())
        {
            if !self.selection.retarget(self.store.tasks()) {
                self.flash_stale_draft();
            } else if announce {
                self.flash(format!("{reason}; draft follows its task"));
            }
        } else {
            self.selection.exit_edit();
            if had_selection && self.visual_prompt_open() {
                self.close_prompt();
                self.flash(format!("{reason}; selection cleared, prompt closed"));
            } else if had_selection && self.calendar_state().is_some_and(|s| s.bulk) {
                // The Visual `r` calendar applies to the selection just
                // dropped; accepting it would reschedule nothing.
                self.draft_clear();
                self.mode = Mode::Visual;
                self.flash(format!("{reason}; selection cleared, reschedule cancelled"));
            } else if announce {
                self.flash(reason);
            }
        }
        self.recompute_visible();
        self.clamp_cursor();
    }

    /// True while a prompt that applies to the Visual selection is open.
    fn visual_prompt_open(&self) -> bool {
        self.prompt_prior == Mode::Visual
            && matches!(
                self.mode,
                Mode::PromptProject | Mode::PromptContext | Mode::PromptStatus | Mode::PromptGithub
            )
    }

    pub(crate) fn flash_stale_draft(&mut self) {
        self.flash("file changed; draft kept — copy text in terminal, then cancel/reopen task");
    }

    /// Map a store reconcile result to the matching flash + view refresh for a
    /// mutation that produced no change of its own (used on the abort paths).
    pub(crate) fn handle_reconcile_abort(&mut self, r: Reconcile) {
        match r {
            Reconcile::Reloaded => self.on_reload(),
            Reconcile::ReadError => self.flash("read failed"),
            Reconcile::Unchanged => {}
        }
    }

    /// Surface a [`DrainReport`] from `Store::drain_inbox` as a flash, matching
    /// the wording the inline drain used to emit, and refresh the view when
    /// tasks were merged. A drain that adopted a disk change first is handled
    /// like any reload.
    pub(crate) fn apply_drain(&mut self, report: DrainReport) {
        if report.reloaded {
            self.on_reload();
        }
        if report.merged > 0 {
            self.recompute_visible();
            self.clamp_cursor();
        }
        if let Some(err) = report.error {
            self.flash(err);
        } else if report.merged > 0 {
            if report.skipped > 0 {
                self.flash(format!(
                    "merged {} from inbox ({} skipped)",
                    report.merged, report.skipped
                ));
            } else {
                self.flash(format!("merged {} from inbox", report.merged));
            }
        } else if report.skipped > 0 {
            self.flash(format!(
                "inbox: {} unparseable, nothing merged",
                report.skipped
            ));
        }
    }

    /// Run the post-mutation hook for whatever the last key (or inbox drain)
    /// committed. If the hook rewrote the task files the store has already
    /// taken the rewrite in, keeping undo history and without the "file
    /// changed on disk" flash; refresh the view and re-point index-holding
    /// state, which may now name different tasks (see
    /// [`App::after_rewrite`]). A failed hook only flashes.
    pub fn run_pending_hook(&mut self) {
        let Some(run) = self.store.run_pending_hook() else {
            return;
        };
        if run.adopted {
            self.after_rewrite("hook rewrote tasks", false);
        }
        if run.report.failed() {
            self.flash(run.report.diagnostic());
        }
    }

    /// Apply a freshly loaded [`Config`] at runtime — used by the hot-reload
    /// watcher. Rebuilds `prefs` and `saved_filters` from the new config
    /// values, then refreshes the visible task cache so theme/density/sort/
    /// layout changes take effect immediately.
    pub fn reload_config(&mut self, new_cfg: Config) {
        self.store.set_hooks(new_cfg.hooks.clone());
        self.store.set_complete_parent_with_subtasks(
            new_cfg.complete_parent_with_subtasks.unwrap_or(false),
        );
        self.store
            .set_track_updated(new_cfg.track_updated.unwrap_or(false));
        // The own-save hash is content-based, so it stays valid across the
        // rebuild: a second queued watcher signal echoing the same save
        // must still read as ours.
        let saved_hash = self.prefs.take_saved_hash();
        self.prefs = Prefs::from_config(new_cfg.clone());
        self.prefs.set_saved_hash(saved_hash);
        self.saved_filters = new_cfg
            .filters
            .iter()
            .map(|(name, query)| SavedFilter {
                name: name.clone(),
                query: query.clone(),
            })
            .collect();
        self.recompute_visible();
    }

    /// Reconcile against disk and drain the inbox. Returns `true` when it is
    /// safe to proceed (disk unchanged); `false` when the file was reloaded or
    /// unreadable. The TUI uses this on idle ticks; input dispatch uses
    /// `poll_external_changes` to keep local draft recovery available.
    pub fn check_external_changes(&mut self) -> bool {
        matches!(self.poll_external_changes(), Reconcile::Unchanged)
    }

    /// Keep the reconcile outcome available to input dispatch: a failed read
    /// blocks persistence, but must not block local draft editing or cancel.
    /// Successful reloads still invalidate row identities and consume the key.
    /// On the welcome screen no todo.txt has been chosen yet, so nothing is
    /// reconciled and no inbox is drained into the placeholder path.
    pub fn poll_external_changes(&mut self) -> Reconcile {
        if self.mode == Mode::Welcome {
            return Reconcile::Unchanged;
        }
        let reconcile = self.store.reconcile();
        match reconcile {
            Reconcile::Reloaded => self.on_reload(),
            Reconcile::ReadError => self.flash(if self.mode == Mode::Insert {
                "read failed; draft kept"
            } else {
                "read failed"
            }),
            Reconcile::Unchanged => {}
        }
        // Inbox draining also persists tasks. Leave captures pending when
        // disk content could not be verified, just as store mutators do.
        if reconcile != Reconcile::ReadError {
            let report = self.store.drain_inbox();
            self.apply_drain(report);
            self.run_pending_hook();
        }
        reconcile
    }
}

/// Where the share overlay's capture server runs.
enum Share {
    /// A background `tuxedo serve`; it may stop at any time.
    Background(ShareInfo),
    /// This process's own server, alive as long as the TUI.
    Own(ShareInfo),
}
