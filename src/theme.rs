use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use toml_edit::{Document, Value};

use crate::config::toml_text;

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub name: &'static str,
    pub bg: Ink,
    pub panel: Ink,
    pub border: Ink,
    pub fg: Ink,
    pub dim: Ink,
    pub accent: Ink,
    pub cursor: Ink,
    #[allow(dead_code)]
    pub selection: Ink,
    pub statusbar: Ink,
    pub status_fg: Ink,
    pub mode_fg: Ink,
    pub mode_bg: Ink,
    pub pri_a: Ink,
    pub pri_b: Ink,
    pub pri_c: Ink,
    pub pri_d: Ink,
    pub pri_other: Ink,
    pub project: Ink,
    pub context: Ink,
    pub due: Ink,
    pub overdue: Ink,
    pub today: Ink,
    pub done: Ink,
    pub selected: Ink,
    pub matched: Ink,
    /// Optional per-element overrides; unset elements fall back to the
    /// base palette above (see `elements!`).
    pub el: Elements,
}

/// A themed foreground: a color plus optional text modifiers (bold, italic,
/// ...) parsed from trailing style words in a theme file, e.g. `"#ff5555 bold"`.
/// Modifiers apply only where the ink is used as a foreground via `ink`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ink {
    pub color: Color,
    pub mods: Modifier,
}

impl Ink {
    pub const fn new(color: Color) -> Ink {
        Ink {
            color,
            mods: Modifier::empty(),
        }
    }

    /// This ink with its color passed through `f`; modifiers are kept.
    fn map(self, f: impl Fn(Color) -> Color) -> Ink {
        Ink {
            color: f(self.color),
            mods: self.mods,
        }
    }
}

impl From<Ink> for Style {
    fn from(i: Ink) -> Style {
        Style::default().ink(i)
    }
}

/// Apply an [`Ink`] as the foreground of a style: sets the color and adds
/// its modifiers.
pub trait InkStyle {
    fn ink(self, ink: Ink) -> Self;
}

impl InkStyle for Style {
    fn ink(self, ink: Ink) -> Style {
        self.fg(ink.color).add_modifier(ink.mods)
    }
}

impl Theme {
    pub fn priority_color(&self, p: char) -> Ink {
        match p {
            'A' => self.pri_a,
            'B' => self.pri_b,
            'C' => self.pri_c,
            'D' => self.pri_d,
            _ => self.pri_other,
        }
    }

    /// This theme with every color passed through `f`.
    fn map_colors(&self, f: impl Fn(Color) -> Color) -> Theme {
        Theme {
            name: self.name,
            bg: self.bg.map(&f),
            panel: self.panel.map(&f),
            border: self.border.map(&f),
            fg: self.fg.map(&f),
            dim: self.dim.map(&f),
            accent: self.accent.map(&f),
            cursor: self.cursor.map(&f),
            selection: self.selection.map(&f),
            statusbar: self.statusbar.map(&f),
            status_fg: self.status_fg.map(&f),
            mode_fg: self.mode_fg.map(&f),
            mode_bg: self.mode_bg.map(&f),
            pri_a: self.pri_a.map(&f),
            pri_b: self.pri_b.map(&f),
            pri_c: self.pri_c.map(&f),
            pri_d: self.pri_d.map(&f),
            pri_other: self.pri_other.map(&f),
            project: self.project.map(&f),
            context: self.context.map(&f),
            due: self.due.map(&f),
            overdue: self.overdue.map(&f),
            today: self.today.map(&f),
            done: self.done.map(&f),
            selected: self.selected.map(&f),
            matched: self.matched.map(&f),
            el: self.el.map(&f),
        }
    }
}

/// Requested color depth (`color_mode` in config.toml).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorMode {
    /// Pick from the environment; see [`ColorMode::resolve`].
    #[default]
    Auto,
    Truecolor,
    Ansi256,
}

impl ColorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ColorMode::Auto => "auto",
            ColorMode::Truecolor => "truecolor",
            ColorMode::Ansi256 => "256",
        }
    }

    /// Whether colors must be downsampled to the xterm 256-color palette.
    /// `auto` trusts `COLORTERM=truecolor|24bit`, otherwise downsamples only
    /// for Apple Terminal (`TERM_PROGRAM=Apple_Terminal`), which lacks 24-bit
    /// color on many macOS versions; every other terminal keeps truecolor.
    pub fn use_256(self, colorterm: Option<&str>, term_program: Option<&str>) -> bool {
        match self {
            ColorMode::Truecolor => false,
            ColorMode::Ansi256 => true,
            ColorMode::Auto => {
                !matches!(colorterm, Some("truecolor" | "24bit"))
                    && term_program == Some("Apple_Terminal")
            }
        }
    }

    /// [`ColorMode::use_256`] against the process environment.
    pub fn use_256_from_env(self) -> bool {
        let colorterm = std::env::var("COLORTERM").ok();
        let term_program = std::env::var("TERM_PROGRAM").ok();
        self.use_256(colorterm.as_deref(), term_program.as_deref())
    }
}

impl std::fmt::Display for ColorMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ColorMode {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto" => Ok(ColorMode::Auto),
            "truecolor" | "24bit" => Ok(ColorMode::Truecolor),
            "256" => Ok(ColorMode::Ansi256),
            _ => Err(()),
        }
    }
}

/// Map an RGB color to the nearest xterm-256 index, choosing between the
/// 6x6x6 cube (16-231) and the gray ramp (232-255). The 16 system colors are
/// skipped because terminals remap them. Non-RGB colors pass through.
pub fn to_ansi256(c: Color) -> Color {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let Color::Rgb(r, g, b) = c else {
        return c;
    };
    let nearest_level = |v: u8| -> usize {
        (0..LEVELS.len())
            .min_by_key(|&i| LEVELS[i].abs_diff(v))
            .expect("non-empty")
    };
    let dist = |(r2, g2, b2): (u8, u8, u8)| -> u32 {
        [(r, r2), (g, g2), (b, b2)]
            .iter()
            .map(|&(a, b)| u32::from(a.abs_diff(b)).pow(2))
            .sum()
    };
    let (ri, gi, bi) = (nearest_level(r), nearest_level(g), nearest_level(b));
    let cube = (LEVELS[ri], LEVELS[gi], LEVELS[bi]);
    let cube_idx = 16 + 36 * ri + 6 * gi + bi;
    // Gray ramp: 24 steps, value 8 + 10*i.
    let avg = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
    let gi_ramp = (avg.saturating_sub(3) / 10).min(23) as u8;
    let gv = 8 + 10 * gi_ramp;
    let idx = if dist((gv, gv, gv)) < dist(cube) {
        232 + gi_ramp
    } else {
        cube_idx as u8
    };
    Color::Indexed(idx)
}

/// Declares the optional per-element color overrides. Each entry is
/// `accessor = "theme.key" => |t| fallback;` — the accessor returns the
/// override when the theme file sets `theme.key`, else `fallback`, which may
/// reference base fields or other element accessors.
macro_rules! elements {
    ($( $(#[$doc:meta])* $field:ident = $key:literal => |$t:ident| $fallback:expr ;)*) => {
        #[derive(Debug, Clone, Copy, Default, PartialEq)]
        pub struct Elements {
            $( pub $field: Option<Ink>, )*
        }

        impl Elements {
            pub const NONE: Elements = Elements { $( $field: None, )* };

            /// Every element key accepted in a theme file.
            #[cfg(test)]
            pub const KEYS: &'static [&'static str] = &[$($key),*];

            fn map(self, f: impl Fn(Color) -> Color) -> Elements {
                Elements { $( $field: self.$field.map(|i| i.map(&f)), )* }
            }

            fn slot(&mut self, key: &str) -> Option<&mut Option<Ink>> {
                match key {
                    $( $key => Some(&mut self.$field), )*
                    _ => None,
                }
            }
        }

        impl Theme {
            $(
                $(#[$doc])*
                pub fn $field(&self) -> Ink {
                    let $t = self;
                    self.el.$field.unwrap_or($fallback)
                }
            )*
        }
    };
}

elements! {
    /// Completion popup, unselected row background.
    autocomplete_bg = "autocomplete.bg" => |t| t.panel;
    /// Completion popup, unselected row text.
    autocomplete_fg = "autocomplete.fg" => |t| t.fg;
    /// Completion popup, selected row background.
    autocomplete_sel_bg = "autocomplete.sel_bg" => |t| t.accent;
    /// Completion popup, selected row text.
    autocomplete_sel_fg = "autocomplete.sel_fg" => |t| t.bg;
    /// `+`/`@` sigil on the selected completion row.
    autocomplete_sigil_sel = "autocomplete.sigil_sel" => |t| t.autocomplete_sel_fg();

    /// Mode chip background in NORMAL.
    mode_normal_bg = "mode.normal_bg" => |t| t.mode_bg;
    /// Mode chip background in INSERT.
    mode_insert_bg = "mode.insert_bg" => |t| t.mode_bg;
    /// Mode chip background in SEARCH.
    mode_search_bg = "mode.search_bg" => |t| t.mode_bg;
    /// Mode chip background in VISUAL.
    mode_visual_bg = "mode.visual_bg" => |t| t.mode_bg;

    /// Dialog / overlay title text.
    dialog_title = "dialog.title" => |t| t.accent;
    /// Dialog / overlay border.
    dialog_border = "dialog.border" => |t| t.border;
    /// `›` prompt in the task editor.
    dialog_prompt = "dialog.prompt" => |t| t.accent;

    /// PROJECTS heading in the filters panel.
    filters_projects_heading = "filters.projects_heading" => |t| t.project;
    /// CONTEXTS heading in the filters panel.
    filters_contexts_heading = "filters.contexts_heading" => |t| t.context;
    /// SAVED heading in the filters panel.
    filters_saved_heading = "filters.saved_heading" => |t| t.accent;
    /// Saved filter names.
    filters_saved = "filters.saved" => |t| t.accent;
    /// `▸` marker on the active filter row.
    filters_marker = "filters.marker" => |t| t.accent;

    /// `▶`/`◀` of the header logo.
    header_logo = "header.logo" => |t| t.accent;
    /// `▮` knot of the header logo.
    header_logo_knot = "header.logo_knot" => |t| t.pri_a;
    /// `sort:` label in the header.
    header_sort = "header.sort" => |t| t.accent;

    /// `▸` / `✓` glyph on the cursor row of the task list.
    list_cursor_marker = "list.cursor_marker" => |t| t.accent;

    /// `[ ]` / `[_]` open status marker.
    marker_open = "marker.open" => |t| t.overdue;
    /// `[x]` done status marker.
    marker_done = "marker.done" => |t| t.project;
    /// `[-]` cancelled status marker.
    marker_cancelled = "marker.cancelled" => |t| t.dim;
    /// `[i]` info status marker.
    marker_info = "marker.info" => |t| t.pri_d;
    /// `[!]` important status marker, and the `[.]` `[..]` `[·]` WIP dots.
    marker_important = "marker.important" => |t| t.context;
    /// `[?]` question status marker.
    marker_question = "marker.question" => |t| t.accent;
    /// Whole body of overdue tasks. Unset keeps the default rendering, so
    /// the list reads `el.list_overdue_text` directly.
    #[allow(dead_code)]
    list_overdue_text = "list.overdue_text" => |t| t.fg;
    /// Text on the cursor row of the task list. When set, it replaces every
    /// token color on that row so the text always contrasts with `cursor`.
    list_cursor_fg = "list.cursor_fg" => |t| t.fg;
}

const fn rgb(r: u8, g: u8, b: u8) -> Ink {
    Ink::new(Color::Rgb(r, g, b))
}

pub const MUTED: Theme = Theme {
    name: "Muted Slate",
    bg: rgb(0x1a, 0x1d, 0x23),
    panel: rgb(0x1f, 0x23, 0x2b),
    border: rgb(0x2a, 0x2f, 0x38),
    fg: rgb(0xc8, 0xcc, 0xd4),
    dim: rgb(0x6b, 0x72, 0x80),
    accent: rgb(0x8a, 0xa9, 0xc9),
    cursor: rgb(0x3a, 0x41, 0x50),
    selection: rgb(0x2f, 0x39, 0x47),
    statusbar: rgb(0x25, 0x2a, 0x33),
    status_fg: rgb(0xa8, 0xb0, 0xbc),
    mode_fg: rgb(0x1a, 0x1d, 0x23),
    mode_bg: rgb(0x8a, 0xa9, 0xc9),
    pri_a: rgb(0xe0, 0x7a, 0x7a),
    pri_b: rgb(0xd4, 0xb0, 0x6a),
    pri_c: rgb(0x7a, 0xa6, 0x7a),
    pri_d: rgb(0x7a, 0x9e, 0xc9),
    pri_other: rgb(0x9a, 0x8f, 0xc4),
    project: rgb(0x7f, 0xb3, 0xa8),
    context: rgb(0xc8, 0x9a, 0x6e),
    due: rgb(0xd4, 0xb0, 0x6a),
    overdue: rgb(0xe0, 0x7a, 0x7a),
    today: rgb(0xe0, 0x7a, 0x7a),
    done: rgb(0x5a, 0x62, 0x70),
    selected: rgb(0x2f, 0x39, 0x47),
    matched: rgb(0xd4, 0xb0, 0x6a),
    el: Elements::NONE,
};

pub const DAWN: Theme = Theme {
    name: "Dawn",
    bg: rgb(0xfa, 0xf6, 0xf0),
    panel: rgb(0xf3, 0xed, 0xe2),
    border: rgb(0xe0, 0xd6, 0xc4),
    fg: rgb(0x3d, 0x35, 0x28),
    dim: rgb(0x8a, 0x7e, 0x6a),
    accent: rgb(0xa3, 0x5d, 0x3a),
    cursor: rgb(0xe8, 0xde, 0xc8),
    selection: rgb(0xed, 0xe0, 0xc8),
    statusbar: rgb(0xed, 0xe2, 0xcc),
    status_fg: rgb(0x5a, 0x4f, 0x3d),
    mode_fg: rgb(0xfa, 0xf6, 0xf0),
    mode_bg: rgb(0xa3, 0x5d, 0x3a),
    pri_a: rgb(0xb8, 0x48, 0x3a),
    pri_b: rgb(0xa3, 0x72, 0x2a),
    pri_c: rgb(0x5a, 0x7a, 0x3a),
    pri_d: rgb(0x3a, 0x6a, 0x8a),
    pri_other: rgb(0x7a, 0x4a, 0x8a),
    project: rgb(0x3a, 0x7a, 0x6a),
    context: rgb(0xa3, 0x5d, 0x3a),
    due: rgb(0xa3, 0x72, 0x2a),
    overdue: rgb(0xb8, 0x48, 0x3a),
    today: rgb(0xb8, 0x48, 0x3a),
    done: rgb(0xa8, 0x9a, 0x82),
    selected: rgb(0xed, 0xe0, 0xc8),
    matched: rgb(0xa3, 0x72, 0x2a),
    el: Elements::NONE,
};

pub const NORD: Theme = Theme {
    name: "Nord",
    bg: rgb(0x2e, 0x34, 0x40),
    panel: rgb(0x3b, 0x42, 0x52),
    border: rgb(0x43, 0x4c, 0x5e),
    fg: rgb(0xd8, 0xde, 0xe9),
    dim: rgb(0x6c, 0x76, 0x86),
    accent: rgb(0x88, 0xc0, 0xd0),
    cursor: rgb(0x43, 0x4c, 0x5e),
    selection: rgb(0x43, 0x4c, 0x5e),
    statusbar: rgb(0x3b, 0x42, 0x52),
    status_fg: rgb(0xd8, 0xde, 0xe9),
    mode_fg: rgb(0x2e, 0x34, 0x40),
    mode_bg: rgb(0x88, 0xc0, 0xd0),
    pri_a: rgb(0xbf, 0x61, 0x6a),
    pri_b: rgb(0xeb, 0xcb, 0x8b),
    pri_c: rgb(0xa3, 0xbe, 0x8c),
    pri_d: rgb(0x81, 0xa1, 0xc1),
    pri_other: rgb(0xb4, 0x8e, 0xad),
    project: rgb(0xa3, 0xbe, 0x8c),
    context: rgb(0xd0, 0x87, 0x70),
    due: rgb(0xeb, 0xcb, 0x8b),
    overdue: rgb(0xbf, 0x61, 0x6a),
    today: rgb(0xbf, 0x61, 0x6a),
    done: rgb(0x4c, 0x56, 0x6a),
    selected: rgb(0x43, 0x4c, 0x5e),
    matched: rgb(0xeb, 0xcb, 0x8b),
    el: Elements::NONE,
};

pub const MATRIX: Theme = Theme {
    name: "Matrix",
    bg: rgb(0x0a, 0x12, 0x0a),
    panel: rgb(0x0f, 0x1a, 0x0f),
    border: rgb(0x1a, 0x2a, 0x1a),
    fg: rgb(0x7f, 0xcc, 0x7f),
    dim: rgb(0x3f, 0x6a, 0x3f),
    accent: rgb(0x9f, 0xff, 0x9f),
    cursor: rgb(0x1a, 0x2e, 0x1a),
    selection: rgb(0x1f, 0x3a, 0x1f),
    statusbar: rgb(0x0f, 0x1a, 0x0f),
    status_fg: rgb(0x7f, 0xcc, 0x7f),
    mode_fg: rgb(0x0a, 0x12, 0x0a),
    mode_bg: rgb(0x9f, 0xff, 0x9f),
    pri_a: rgb(0xff, 0x8c, 0x8c),
    pri_b: rgb(0xff, 0xd6, 0x6e),
    pri_c: rgb(0x9f, 0xff, 0x9f),
    pri_d: rgb(0x7f, 0xd0, 0xff),
    pri_other: rgb(0xcf, 0x9f, 0xff),
    project: rgb(0x9f, 0xff, 0x9f),
    context: rgb(0xff, 0xb5, 0x6e),
    due: rgb(0xff, 0xd6, 0x6e),
    overdue: rgb(0xff, 0x8c, 0x8c),
    today: rgb(0xff, 0x8c, 0x8c),
    done: rgb(0x3f, 0x6a, 0x3f),
    selected: rgb(0x1f, 0x3a, 0x1f),
    matched: rgb(0xff, 0xd6, 0x6e),
    el: Elements::NONE,
};

pub const TERMINAL: Theme = Theme {
    name: "Terminal",
    bg: Ink::new(Color::Reset),
    panel: Ink::new(Color::Reset),
    border: Ink::new(Color::DarkGray),
    fg: Ink::new(Color::Rgb(220, 220, 220)),
    dim: Ink::new(Color::DarkGray),
    accent: Ink::new(Color::Cyan),
    // ANSI white behind ANSI black: the cursor row stays readable on any
    // palette, whatever the palette's DarkGray or accent colors look like.
    cursor: Ink::new(Color::Gray),
    selection: Ink::new(Color::DarkGray),
    statusbar: Ink::new(Color::Reset),
    status_fg: Ink::new(Color::Reset),
    mode_fg: Ink::new(Color::Black),
    mode_bg: Ink::new(Color::Cyan),
    pri_a: Ink::new(Color::Red),
    pri_b: Ink::new(Color::Yellow),
    pri_c: Ink::new(Color::Green),
    pri_d: Ink::new(Color::Blue),
    pri_other: Ink::new(Color::Magenta),
    project: Ink::new(Color::Green),
    context: Ink::new(Color::Yellow),
    due: Ink::new(Color::Yellow),
    overdue: Ink::new(Color::Red),
    today: Ink::new(Color::Red),
    done: Ink::new(Color::DarkGray),
    selected: Ink::new(Color::DarkGray),
    matched: Ink::new(Color::Yellow),
    el: Elements {
        list_cursor_fg: Some(Ink::new(Color::Black)),
        ..Elements::NONE
    },
};

pub const BUILT_IN: &[&Theme] = &[&MUTED, &DAWN, &NORD, &MATRIX, &TERMINAL];

static REGISTRY: OnceLock<Vec<&'static Theme>> = OnceLock::new();

/// Install the runtime theme registry. Built-in themes are prepended in their
/// canonical order, followed by `user_themes` in the order supplied. Each
/// user `Theme` is `Box::leak`ed to satisfy the `&'static Theme` contract
/// used throughout the UI; themes live for the whole program lifetime so the
/// leak is bounded and intentional.
///
/// Must be called once at startup, before any call to `all()` that needs to
/// see user themes. Subsequent calls are no-ops (the first init wins) so test
/// binaries with multiple integration tests don't race.
///
/// With `use_256`, every RGB color of every theme is downsampled to the
/// nearest xterm-256 index here, the single place themes enter the UI.
pub fn init(user_themes: Vec<Theme>, use_256: bool) {
    let _ = REGISTRY.set(registry(user_themes, use_256));
}

fn registry(user_themes: Vec<Theme>, use_256: bool) -> Vec<&'static Theme> {
    if use_256 {
        BUILT_IN
            .iter()
            .map(|t| **t)
            .chain(user_themes)
            .map(|t| &*Box::leak(Box::new(t.map_colors(to_ansi256))))
            .collect()
    } else {
        let mut v: Vec<&'static Theme> = BUILT_IN.to_vec();
        for t in user_themes {
            v.push(Box::leak(Box::new(t)));
        }
        v
    }
}

/// All themes available for selection, in cycle order. If `init` was never
/// called (unit tests, examples), falls back to the built-in set only.
pub fn all() -> &'static [&'static Theme] {
    REGISTRY.get_or_init(|| BUILT_IN.to_vec()).as_slice()
}

/// Resolve `${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/themes`. Returns None
/// when no absolute base exists: XDG_CONFIG_HOME unset/relative and HOME
/// unset, empty or relative.
pub fn themes_dir() -> Option<PathBuf> {
    Some(crate::xdg::config_home()?.join("tuxedo").join("themes"))
}

/// Read every `*.toml` file in `dir`, parse it as a theme, and return the
/// successfully-loaded themes plus one warning per skipped file. Files are
/// processed in sorted filename order so the cycle order is deterministic.
///
/// Skip conditions (each produces a warning):
/// - file can't be read
/// - file doesn't contain all 26 required fields, or has an unparseable color
/// - theme `name` collides with a built-in or an already-loaded user theme
///
/// A non-existent directory is treated as "no themes" (no warning) — this is
/// the first-run case.
pub fn load_user_themes(dir: &Path) -> (Vec<Theme>, Vec<String>) {
    let mut themes = Vec::new();
    let mut warnings = Vec::new();

    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (themes, warnings),
        Err(e) => {
            warnings.push(format!("themes dir: {e}"));
            return (themes, warnings);
        }
    };

    let mut files: Vec<PathBuf> = entries
        .filter_map(|r| r.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("toml"))
        .collect();
    files.sort();

    let mut seen_names: Vec<String> = BUILT_IN.iter().map(|t| t.name.to_string()).collect();

    for path in files {
        let display = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let body = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                warnings.push(format!("themes/{display}: {e}"));
                continue;
            }
        };
        match parse_theme(&body) {
            Ok(theme) => {
                if seen_names.iter().any(|n| n == theme.name) {
                    warnings.push(format!(
                        "themes/{display}: name '{}' already in use, skipped",
                        theme.name
                    ));
                    continue;
                }
                seen_names.push(theme.name.to_string());
                themes.push(theme);
            }
            Err(e) => warnings.push(format!("themes/{display}: {e}")),
        }
    }

    (themes, warnings)
}

/// Parse a theme file body. The `name` field becomes the display name and is
/// leaked into a `&'static str` so the resulting `Theme` matches built-ins
/// structurally. All 26 color fields are required; missing or unparseable
/// fields produce a one-line error that names the offending field.
///
/// The body is read as standard TOML, where element keys may be dotted
/// (`mode.insert_bg = …`) or grouped under a `[mode]` table. A body that
/// isn't valid TOML — an older theme with bare values like `bg = #002b36` —
/// is read line by line instead.
fn parse_theme(s: &str) -> Result<Theme, String> {
    let mut name: Option<String> = None;
    let mut colors: std::collections::BTreeMap<&'static str, Ink> =
        std::collections::BTreeMap::new();
    let mut el = Elements::NONE;

    let mut apply = |lineno: usize, k: &str, v: &str| -> Result<(), String> {
        if k == "name" {
            if v.is_empty() {
                return Err(format!("line {lineno}: empty name"));
            }
            name = Some(v.to_string());
        } else if let Some(field) = match_color_field(k) {
            let color = parse_ink(v).ok_or_else(|| {
                format!(
                    "line {lineno}: field '{field}' has invalid color '{v}' (expected #rrggbb or reset/transparent, optionally followed by bold/italic/underline/dim/reversed)"
                )
            })?;
            colors.insert(field, color);
        } else if let Some(slot) = el.slot(k) {
            let color = parse_ink(v).ok_or_else(|| {
                format!(
                    "line {lineno}: element '{k}' has invalid color '{v}' (expected #rrggbb or reset/transparent, optionally followed by bold/italic/underline/dim/reversed)"
                )
            })?;
            *slot = Some(color);
        }
        // unknown keys are ignored for forward compatibility
        Ok(())
    };

    match Document::parse(s) {
        Ok(doc) => {
            let line = |v: &Value| {
                v.span()
                    .map_or(0, |r| s[..r.start].matches('\n').count() + 1)
            };
            for (k, item) in doc.as_table().iter() {
                if let Some(table) = item.as_table_like() {
                    for (sub, item) in table.iter() {
                        if let Some(v) = item.as_value() {
                            let text = toml_text(v).unwrap_or_default();
                            apply(line(v), &format!("{k}.{sub}"), &text)?;
                        }
                    }
                } else if let Some(v) = item.as_value() {
                    apply(line(v), k, &toml_text(v).unwrap_or_default())?;
                }
            }
        }
        Err(_) => {
            for (lineno, raw) in s.lines().enumerate() {
                let line = raw.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                apply(lineno + 1, k.trim(), unquote(v.trim()))?;
            }
        }
    }

    let name = name.ok_or_else(|| "missing field 'name'".to_string())?;

    let get = |field: &'static str| -> Result<Ink, String> {
        colors
            .get(field)
            .copied()
            .ok_or_else(|| format!("missing field '{field}'"))
    };

    let leaked_name: &'static str = Box::leak(name.into_boxed_str());

    Ok(Theme {
        name: leaked_name,
        bg: get("bg")?,
        panel: get("panel")?,
        border: get("border")?,
        fg: get("fg")?,
        dim: get("dim")?,
        accent: get("accent")?,
        cursor: get("cursor")?,
        selection: get("selection")?,
        statusbar: get("statusbar")?,
        status_fg: get("status_fg")?,
        mode_fg: get("mode_fg")?,
        mode_bg: get("mode_bg")?,
        pri_a: get("pri_a")?,
        pri_b: get("pri_b")?,
        pri_c: get("pri_c")?,
        pri_d: get("pri_d")?,
        pri_other: get("pri_other")?,
        project: get("project")?,
        context: get("context")?,
        due: get("due")?,
        overdue: get("overdue")?,
        today: get("today")?,
        done: get("done")?,
        selected: get("selected")?,
        matched: get("matched")?,
        el,
    })
}

const COLOR_FIELDS: &[&str] = &[
    "bg",
    "panel",
    "border",
    "fg",
    "dim",
    "accent",
    "cursor",
    "selection",
    "statusbar",
    "status_fg",
    "mode_fg",
    "mode_bg",
    "pri_a",
    "pri_b",
    "pri_c",
    "pri_d",
    "pri_other",
    "project",
    "context",
    "due",
    "overdue",
    "today",
    "done",
    "selected",
    "matched",
];

fn match_color_field(k: &str) -> Option<&'static str> {
    COLOR_FIELDS.iter().copied().find(|f| *f == k)
}

/// Parse a theme value: a color (see [`parse_color`]) optionally followed by
/// whitespace-separated style words (`bold`, `italic`, `underline`, `dim`,
/// `reversed`; case-insensitive). Any unknown word rejects the whole value.
fn parse_ink(s: &str) -> Option<Ink> {
    let mut words = s.split_whitespace();
    let mut ink = Ink::new(parse_color(words.next()?)?);
    for w in words {
        ink.mods |= match w.to_ascii_lowercase().as_str() {
            "bold" => Modifier::BOLD,
            "italic" => Modifier::ITALIC,
            "underline" => Modifier::UNDERLINED,
            "dim" => Modifier::DIM,
            "reversed" => Modifier::REVERSED,
            _ => return None,
        };
    }
    Some(ink)
}

/// Parse a color value. Accepts `#rrggbb` hex or the keywords `reset` /
/// `transparent` (both map to `Color::Reset`, inheriting the terminal bg).
fn parse_color(s: &str) -> Option<Color> {
    if s.eq_ignore_ascii_case("reset") || s.eq_ignore_ascii_case("transparent") {
        return Some(Color::Reset);
    }
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

fn unquote(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_mode_detection_matrix() {
        let apple = Some("Apple_Terminal");
        let iterm = Some("iTerm.app");
        // auto: COLORTERM wins, then Apple Terminal downsamples, else truecolor.
        assert!(!ColorMode::Auto.use_256(Some("truecolor"), apple));
        assert!(!ColorMode::Auto.use_256(Some("24bit"), apple));
        assert!(ColorMode::Auto.use_256(None, apple));
        assert!(ColorMode::Auto.use_256(Some("8bit"), apple));
        assert!(!ColorMode::Auto.use_256(None, iterm));
        assert!(!ColorMode::Auto.use_256(None, None));
        // Explicit modes ignore the environment.
        assert!(ColorMode::Ansi256.use_256(Some("truecolor"), iterm));
        assert!(!ColorMode::Truecolor.use_256(None, apple));
    }

    #[test]
    fn to_ansi256_picks_nearest_index() {
        assert_eq!(to_ansi256(rgb(0, 0, 0).color), Color::Indexed(16));
        assert_eq!(to_ansi256(rgb(255, 255, 255).color), Color::Indexed(231));
        assert_eq!(to_ansi256(rgb(255, 0, 0).color), Color::Indexed(196));
        assert_eq!(to_ansi256(rgb(0x5f, 0x87, 0xaf).color), Color::Indexed(67));
        // Near-grays land on the gray ramp, not the coarse cube.
        assert_eq!(to_ansi256(rgb(0x1a, 0x1d, 0x23).color), Color::Indexed(234));
        assert_eq!(to_ansi256(rgb(0x80, 0x80, 0x80).color), Color::Indexed(244));
        // Reset and named/indexed colors are left alone.
        assert_eq!(to_ansi256(Color::Reset), Color::Reset);
        assert_eq!(to_ansi256(Color::Cyan), Color::Cyan);
        assert_eq!(to_ansi256(Color::Indexed(42)), Color::Indexed(42));
    }

    #[test]
    fn registry_downsamples_every_theme_in_256_mode() {
        let mut user = MUTED;
        user.name = "Custom";
        user.el.header_logo = Some(rgb(0xff, 0x00, 0x00));
        user.fg.mods = Modifier::BOLD;
        let reg = registry(vec![user], true);
        assert_eq!(reg.len(), BUILT_IN.len() + 1);
        for t in &reg {
            let all = [
                t.bg,
                t.fg,
                t.cursor,
                t.accent,
                t.pri_a,
                t.matched,
                t.header_logo(),
            ];
            assert!(
                all.iter().all(|i| !matches!(i.color, Color::Rgb(..))),
                "{} kept an RGB color",
                t.name
            );
        }
        assert_eq!(
            reg[BUILT_IN.len()].el.header_logo,
            Some(Ink::new(Color::Indexed(196)))
        );
        // Style words survive the downsampling.
        assert_eq!(reg[BUILT_IN.len()].fg.mods, Modifier::BOLD);
        let terminal = reg
            .iter()
            .find(|t| t.name == TERMINAL.name)
            .expect("Terminal theme");
        assert_eq!(terminal.bg.color, Color::Reset);
        assert_eq!(terminal.pri_a.color, Color::Red);
        // Truecolor keeps the built-ins untouched.
        let reg = registry(Vec::new(), false);
        assert_eq!(reg[0].bg, MUTED.bg);
    }

    const FULL_THEME: &str = "\
name = Solarized Dark
bg = #002b36
panel = #073642
border = #586e75
fg = #93a1a1
dim = #657b83
accent = #b58900
cursor = #073642
selection = #073642
statusbar = #073642
status_fg = #93a1a1
mode_fg = #002b36
mode_bg = #b58900
pri_a = #dc322f
pri_b = #b58900
pri_c = #859900
pri_d = #268bd2
pri_other = #6c71c4
project = #859900
context = #cb4b16
due = #b58900
overdue = #dc322f
today = #dc322f
done = #586e75
selected = #073642
matched = #b58900
";

    #[test]
    fn parse_color_accepts_lower_and_upper_hex() {
        assert_eq!(parse_color("#1a2b3c"), Some(Color::Rgb(0x1a, 0x2b, 0x3c)));
        assert_eq!(parse_color("#1A2B3C"), Some(Color::Rgb(0x1a, 0x2b, 0x3c)));
        assert_eq!(parse_color("#000000"), Some(Color::Rgb(0, 0, 0)));
        assert_eq!(parse_color("#ffffff"), Some(Color::Rgb(255, 255, 255)));
    }

    #[test]
    fn parse_color_rejects_bad_shapes() {
        assert_eq!(parse_color("1a2b3c"), None); // no #
        assert_eq!(parse_color("#fff"), None); // 3 chars
        assert_eq!(parse_color("#xyzxyz"), None); // non-hex
        assert_eq!(parse_color("#1a2b3"), None); // 5 chars
        assert_eq!(parse_color(""), None);
        assert_eq!(parse_color("#"), None);
    }

    #[test]
    fn parse_theme_full_roundtrip() {
        let t = parse_theme(FULL_THEME).expect("parse should succeed");
        assert_eq!(t.name, "Solarized Dark");
        assert_eq!(t.bg.color, Color::Rgb(0x00, 0x2b, 0x36));
        assert_eq!(t.matched.color, Color::Rgb(0xb5, 0x89, 0x00));
        // priority_color stays wired through the parsed theme
        assert_eq!(t.priority_color('A').color, Color::Rgb(0xdc, 0x32, 0x2f));
        assert_eq!(t.priority_color('Z').color, Color::Rgb(0x6c, 0x71, 0xc4));
    }

    #[test]
    fn parse_theme_missing_name() {
        let body = FULL_THEME.replace("name = Solarized Dark\n", "");
        let err = parse_theme(&body).expect_err("should reject missing name");
        assert!(err.contains("name"), "error should mention 'name': {err}");
    }

    #[test]
    fn parse_theme_missing_field_names_it() {
        let body = FULL_THEME.replace("accent = #b58900\n", "");
        let err = parse_theme(&body).expect_err("should reject missing accent");
        assert!(err.contains("accent"), "error should name 'accent': {err}");
    }

    #[test]
    fn parse_theme_bad_color_names_field() {
        let body = FULL_THEME.replace("accent = #b58900", "accent = not-a-color");
        let err = parse_theme(&body).expect_err("should reject bad color");
        assert!(err.contains("accent"), "error should name 'accent': {err}");
    }

    #[test]
    fn parse_theme_quoted_name_unquoted() {
        let body = FULL_THEME.replace("name = Solarized Dark", "name = \"Solarized Dark\"");
        let t = parse_theme(&body).expect("parse should succeed");
        assert_eq!(t.name, "Solarized Dark");
    }

    #[test]
    fn parse_theme_ignores_unknown_keys_and_comments() {
        let body = format!("# hello\nbogus = whatever\n{FULL_THEME}");
        let t = parse_theme(&body).expect("parse should succeed");
        assert_eq!(t.name, "Solarized Dark");
    }

    #[test]
    fn elements_fall_back_to_base_palette() {
        let t = parse_theme(FULL_THEME).expect("parse should succeed");
        assert_eq!(t.el, Elements::NONE);
        assert_eq!(t.autocomplete_sel_bg(), t.accent);
        assert_eq!(t.autocomplete_sel_fg(), t.bg);
        assert_eq!(t.autocomplete_sigil_sel(), t.bg);
        assert_eq!(t.mode_insert_bg(), t.mode_bg);
        assert_eq!(t.dialog_border(), t.border);
        assert_eq!(t.filters_contexts_heading(), t.context);
        assert_eq!(t.header_logo_knot(), t.pri_a);
    }

    #[test]
    fn elements_override_and_chain() {
        let body =
            format!("{FULL_THEME}\nautocomplete.sel_fg = #111111\nmode.insert_bg = #333333\n");
        let t = parse_theme(&body).expect("parse should succeed");
        assert_eq!(t.autocomplete_sel_fg(), rgb(0x11, 0x11, 0x11));
        // sigil_sel chains to sel_fg when unset
        assert_eq!(t.autocomplete_sigil_sel(), rgb(0x11, 0x11, 0x11));
        // per-mode override wins, other modes chain to the base mode_bg
        assert_eq!(t.mode_insert_bg(), rgb(0x33, 0x33, 0x33));
        assert_eq!(t.mode_normal_bg(), t.mode_bg);
        assert_eq!(t.mode_bg, rgb(0xb5, 0x89, 0x00));
    }

    #[test]
    fn elements_bad_color_names_element() {
        let body = format!("{FULL_THEME}\ndialog.title = nope\n");
        let err = parse_theme(&body).expect_err("bad element color must fail");
        assert!(err.contains("element 'dialog.title'"), "{err}");
    }

    /// `FULL_THEME` with every value quoted, i.e. standard TOML.
    fn full_theme_toml() -> String {
        FULL_THEME
            .lines()
            .map(|line| {
                let (k, v) = line.split_once(" = ").expect("key = value");
                format!("{k} = \"{v}\"\n")
            })
            .collect()
    }

    #[test]
    fn parse_theme_reads_standard_toml() {
        assert!(Document::parse(FULL_THEME).is_err(), "legacy fixture");
        let body = format!(
            "# comment\n{}autocomplete.sel_fg = \"#111111\" # inline comment\n\n[mode]\ninsert_bg = \"#333333\"\n\n[list]\ncursor_fg = \"#000000\"\n",
            full_theme_toml()
        );
        let t = parse_theme(&body).expect("parse should succeed");
        assert_eq!(t.name, "Solarized Dark");
        assert_eq!(t.bg, rgb(0x00, 0x2b, 0x36));
        assert_eq!(t.autocomplete_sel_fg(), rgb(0x11, 0x11, 0x11));
        assert_eq!(t.mode_insert_bg(), rgb(0x33, 0x33, 0x33));
        assert_eq!(t.list_cursor_fg(), rgb(0, 0, 0));
    }

    #[test]
    fn parse_theme_toml_errors_name_field_and_line() {
        let body = full_theme_toml().replace("\"#b58900\"\npri_a", "\"nope\"\npri_a");
        let err = parse_theme(&body).expect_err("bad color must fail");
        assert!(
            err.starts_with("line 13: field 'mode_bg' has invalid color 'nope'"),
            "{err}"
        );
    }

    #[test]
    fn bundled_themes_are_standard_toml() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/themes");
        for entry in fs::read_dir(&dir).expect("docs/themes") {
            let path = entry.expect("dir entry").path();
            let body = fs::read_to_string(&path).expect("read theme");
            assert!(Document::parse(body.as_str()).is_ok(), "{}", path.display());
        }
        let (themes, warnings) = load_user_themes(&dir);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!themes.is_empty());
    }

    #[test]
    fn parse_ink_plain_color_has_no_modifiers() {
        let ink = parse_ink("#ff5555").expect("valid ink");
        assert_eq!(ink, Ink::new(Color::Rgb(0xff, 0x55, 0x55)));
    }

    #[test]
    fn parse_ink_accepts_style_words() {
        let ink = parse_ink("#88c0d0 italic  UNDERLINE").expect("valid ink");
        assert_eq!(ink.color, Color::Rgb(0x88, 0xc0, 0xd0));
        assert_eq!(ink.mods, Modifier::ITALIC | Modifier::UNDERLINED);
        let ink = parse_ink("reset Bold dim reversed").expect("valid ink");
        assert_eq!(ink.color, Color::Reset);
        assert_eq!(
            ink.mods,
            Modifier::BOLD | Modifier::DIM | Modifier::REVERSED
        );
    }

    #[test]
    fn parse_ink_rejects_unknown_word() {
        assert_eq!(parse_ink("#ff5555 bold blink"), None);
        assert_eq!(parse_ink("bold"), None);
        assert_eq!(parse_ink(""), None);
    }

    #[test]
    fn parse_theme_applies_style_words_to_fields_and_elements() {
        let body = FULL_THEME.replace("\nfg = #93a1a1", "\nfg = \"#93a1a1 bold\"")
            + "list.overdue_text = \"#ff0000 italic\"\n";
        let t = parse_theme(&body).expect("valid theme");
        assert_eq!(t.fg.mods, Modifier::BOLD);
        assert_eq!(t.status_fg.mods, Modifier::empty());
        assert_eq!(
            t.el.list_overdue_text,
            Some(Ink {
                color: Color::Rgb(0xff, 0, 0),
                mods: Modifier::ITALIC,
            })
        );
    }

    #[test]
    fn parse_theme_rejects_unknown_style_word() {
        let body = FULL_THEME.replace("\nfg = #93a1a1", "\nfg = #93a1a1 sparkly");
        let err = parse_theme(&body).expect_err("unknown style word must fail");
        assert!(err.contains("field 'fg'"), "{err}");
    }

    #[test]
    fn style_words_parse_in_toml_theme() {
        let body = full_theme_toml().replace("overdue = \"#dc322f\"", "overdue = \"#ff5555 bold\"")
            + "\n[list]\ncursor_fg = \"#000000 italic underline\"\n";
        assert!(Document::parse(body.as_str()).is_ok(), "fixture is TOML");
        let t = parse_theme(&body).expect("valid theme");
        assert_eq!(
            t.overdue,
            Ink {
                color: Color::Rgb(0xff, 0x55, 0x55),
                mods: Modifier::BOLD,
            }
        );
        assert_eq!(
            t.list_cursor_fg(),
            Ink {
                color: Color::Rgb(0, 0, 0),
                mods: Modifier::ITALIC | Modifier::UNDERLINED,
            }
        );
        let bad = full_theme_toml().replace("overdue = \"#dc322f\"", "overdue = \"#ff5555 blink\"");
        let err = parse_theme(&bad).expect_err("unknown style word must fail");
        assert!(err.contains("field 'overdue'"), "{err}");
    }

    #[test]
    fn style_words_parse_in_legacy_theme() {
        let body = FULL_THEME.replace("\noverdue = #dc322f", "\noverdue = #ff5555 bold")
            + "list.cursor_fg = #000000 reversed\n";
        assert!(Document::parse(body.as_str()).is_err(), "fixture is legacy");
        let t = parse_theme(&body).expect("valid theme");
        assert_eq!(
            t.overdue,
            Ink {
                color: Color::Rgb(0xff, 0x55, 0x55),
                mods: Modifier::BOLD,
            }
        );
        assert_eq!(
            t.list_cursor_fg(),
            Ink {
                color: Color::Rgb(0, 0, 0),
                mods: Modifier::REVERSED,
            }
        );
    }

    #[test]
    fn elements_keys_are_unique() {
        let mut keys = Elements::KEYS.to_vec();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), Elements::KEYS.len());
    }

    fn unique_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "tuxedo-themes-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
    }

    #[test]
    fn terminal_theme_uses_terminal_palette() {
        assert_eq!(TERMINAL.bg.color, Color::Reset);
        assert_eq!(TERMINAL.panel.color, Color::Reset);
        assert_eq!(TERMINAL.fg.color, Color::Rgb(220, 220, 220));
        assert_eq!(TERMINAL.pri_a.color, Color::Red);
        assert!(
            BUILT_IN.iter().any(|t| t.name == TERMINAL.name),
            "TERMINAL should be registered in BUILT_IN"
        );
    }

    #[test]
    fn terminal_theme_cursor_row_is_black_on_white() {
        assert_eq!(TERMINAL.cursor.color, Color::Gray);
        assert_eq!(TERMINAL.list_cursor_fg().color, Color::Black);
        // Other built-ins keep their regular fg on the cursor row.
        assert_eq!(MUTED.list_cursor_fg(), MUTED.fg);
    }

    #[test]
    fn load_user_themes_missing_dir_is_silent() {
        let dir = unique_dir("missing");
        let (themes, warnings) = load_user_themes(&dir);
        assert!(themes.is_empty());
        assert!(warnings.is_empty());
    }

    #[test]
    fn load_user_themes_mixes_good_and_bad() {
        let dir = unique_dir("mixed");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create dir");
        fs::write(dir.join("a-good.toml"), FULL_THEME).expect("write good");
        fs::write(dir.join("b-broken.toml"), "name = Broken\nbg = #001122\n")
            .expect("write broken");
        // a non-toml file is ignored entirely (not even a warning)
        fs::write(dir.join("notes.md"), "ignore me").expect("write notes");

        let (themes, warnings) = load_user_themes(&dir);
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].name, "Solarized Dark");
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("b-broken.toml"),
            "warning should name the file: {}",
            warnings[0]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_user_themes_skips_collision_with_builtin() {
        let dir = unique_dir("collision");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create dir");
        // Rename a parsed-fine theme to collide with the built-in Nord.
        let body = FULL_THEME.replace("name = Solarized Dark", "name = Nord");
        fs::write(dir.join("nord-clone.toml"), body).expect("write clone");

        let (themes, warnings) = load_user_themes(&dir);
        assert!(themes.is_empty());
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("Nord") && warnings[0].contains("already in use"),
            "warning should explain collision: {}",
            warnings[0]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_user_themes_processes_in_sorted_order() {
        let dir = unique_dir("order");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create dir");
        fs::write(
            dir.join("z-last.toml"),
            FULL_THEME.replace("name = Solarized Dark", "name = ZTheme"),
        )
        .expect("write z");
        fs::write(
            dir.join("a-first.toml"),
            FULL_THEME.replace("name = Solarized Dark", "name = ATheme"),
        )
        .expect("write a");

        let (themes, _) = load_user_themes(&dir);
        assert_eq!(themes.len(), 2);
        assert_eq!(themes[0].name, "ATheme");
        assert_eq!(themes[1].name, "ZTheme");

        let _ = fs::remove_dir_all(&dir);
    }
}
