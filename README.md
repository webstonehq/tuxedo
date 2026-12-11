# tuxedo

A fast, keyboard-driven terminal UI for [todo.txt](http://todotxt.org/).
Vim-style bindings, atomic writes, instant external-edit detection, and five
hand-tuned themes — all in a single static binary.

```sh
brew install tuxedo
```

[![CI](https://github.com/webstonehq/tuxedo/actions/workflows/ci.yml/badge.svg)](https://github.com/webstonehq/tuxedo/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/webstonehq/tuxedo?logo=github)](https://github.com/webstonehq/tuxedo/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](#license)
[![Rust](https://img.shields.io/badge/rust-2024-orange.svg?logo=rust)](https://www.rust-lang.org)
[![tuxedo on The Terminal Index](https://cli.masoko.net/badge/tuxedo.svg)](https://cli.masoko.net/tools/tuxedo/)

![tuxedo demo](docs/demo.gif)

For a more in-depth walkthrough, please watch [this video](https://www.youtube.com/watch?v=mT1tg6SQ_Ag) by [@IogaMaster](https://github.com/IogaMaster).

## Highlights

- **Pure todo.txt.** Reads and writes the [standard format](https://github.com/todotxt/todo.txt) — every line is plain text you can edit with anything else.
- **TUI and CLI in one binary.** Run `tuxedo` for the interactive UI, or `tuxedo <command>` for a [todo.txt-cli](https://github.com/todotxt/todo.txt-cli)-compatible command line (`add`, `ls`, `do`, `pri`, `archive`, …) — scriptable, with `--json` output and `$TODO_DIR` / `$TODO_FILE` / `$DONE_FILE` support.
- **Natural-language add.** Type prose into the add prompt — `Pay rent monthly on the first, show 3 days before due, project home` — and tuxedo rewrites it to canonical todo.txt for you to review and save. Local, offline, no AI service.
- **Phone capture.** Press `s` for a QR pointing at a tiny PWA on your machine's LAN — type tasks from your phone and they appear in the list. `tuxedo serve start` keeps it running in the background without the TUI. Captures land in a sibling `inbox.txt` first, so any tool that can append a line (shell, iOS Shortcuts, cron) is also a capture source.
- **Vim keys, no surprises.** `j` / `k` to move, `dd` to delete, `gg` / `G` to jump (with vim counts: `5j`, `12G`, `5gg`), `u` to undo (50 levels), `Ctrl-r` to redo, chord prompts (`gg`, `dd`, `fp`, `fc`) that wait for your second key.
- **Command palette.** `:` or `Ctrl-P` opens a fuzzy palette over every action — type a few letters, hit Enter. Fuzzy like the default `/` search, ranked so start-of-label hits beat word-boundary hits beat mid-word hits.
- **Atomic, sync-friendly writes.** Every change goes through write-temp-then-rename. If another process — Dropbox, an editor, a script — modifies the file, tuxedo reloads on the next keypress (or within ~250 ms while idle) and flashes a notice.
- **Sibling-file archive.** `A` moves completed tasks to `done.txt` next to your file, atomically.
- **Filter, sort, multi-select.** Cycle by `+project` or `@context`, sort by priority / due / file order, and bulk-complete or bulk-delete in visual mode.
- **Saved searches.** Name the active `/`-search with `fs`, then recall it any time by cycling saved filters with `ff`. Stored as plain `filter.<name>` lines in the config — hand-editable like everything else.
- **Five themes, three densities.** Cycle with `T` and `D`. Choices persist across runs and hot-reload when you edit `config.toml` externally.
- **No daemon, no database, no cloud.** One file in, one file out.

## Screens

| | |
| --- | --- |
| **Empty state** • cell-bowtie mark and quick-start when the file has no tasks | ![empty](docs/screenshots/empty.svg) |
| **List** • list of todos, optionally grouped | ![empty](docs/screenshots/list.svg) |
| **Archive** • completed tasks grouped by completion date | ![archive](docs/screenshots/archive.svg) |
| **Filter sidebar active** • `fp` cycles projects with j/k, `fc` cycles contexts; saved searches list under a **SAVED** heading with live match counts | ![filter](docs/screenshots/filter.svg) |
| **Command palette** • `:` or `Ctrl-P` opens a fuzzy palette over every action | ![command palette](docs/screenshots/command-palette.svg) |
| **Help** • `?` opens the full keybindings overlay | ![help](docs/screenshots/help.svg) |

<details>
    <summary>How to generate the screenshots and demo</summary>
    <p>The screenshots in the table above are checked-in SVGs. Regenerate them with:</p>
    <pre>mise run screenshots</pre>
    <p>The hero GIF at the top is recorded with <a href="https://github.com/charmbracelet/vhs">vhs</a> from <code>docs/demo.tape</code>. Regenerate it with:</p>
    <pre>mise run demo</pre>
</details>

## Themes

`T` opens a picker over five built-in themes, including Terminal, which respects your terminal palette.

| Muted Slate (default) | Dawn |
| --- | --- |
| ![muted slate](docs/screenshots/theme-muted-slate.svg) | ![dawn](docs/screenshots/theme-dawn.svg) |
| **Nord** | **Matrix** |
| ![nord](docs/screenshots/theme-nord.svg) | ![matrix](docs/screenshots/theme-matrix.svg) |

### Custom themes

Beyond the built-ins, tuxedo loads any `*.toml` file you drop in
`${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/themes/`. Each one joins the `T`
picker in sorted filename order. Ready-made themes live in
[`docs/themes/`](docs/themes) — copy one in and press `T`:

```sh
mkdir -p ~/.config/tuxedo/themes
curl -o ~/.config/tuxedo/themes/gruvbox-dark-soft.toml \
  https://raw.githubusercontent.com/webstonehq/tuxedo/main/docs/themes/gruvbox-dark-soft.toml
```

<details>
<summary>Theme file format and field reference</summary>

A theme file is standard TOML, one `key = "value"` per line. `name` is the
label shown in the picker; every other field is a color value. All fields are
required: a file missing one, carrying an unparseable color, or whose `name`
collides with another theme is skipped with a warning at startup. Older theme
files with unquoted values (`bg = #002b36`) still load.

**Color values** accept two forms:

- `#rrggbb` — a solid hex color (case-insensitive).
- `reset` or `transparent` — inherits the terminal emulator's own background
  color. Useful for `bg`, `panel`, and `statusbar` when you want your
  terminal's opacity, blur, or wallpaper to show through while keeping a
  custom text palette. Both keywords are case-insensitive and behave
  identically (same effect as the built-in **Terminal** theme).

Any color value may be followed by **style words**, separated by spaces:
`bold`, `italic`, `underline`, `dim`, `reversed` (case-insensitive, any
combination). They apply wherever that color is used for text; an unknown
word makes the value invalid, like a bad color.

```toml
overdue = "#ff5555 bold"
project = "#88c0d0 italic underline"
status_fg = "reset bold"
```

| Field | Colors |
| --- | --- |
| `name` | label shown in the `T` picker (the only non-color field) |
| `bg` | window background |
| `panel` | filter and detail panel background |
| `border` | panel and modal borders |
| `fg` | primary text |
| `dim` | secondary / muted text |
| `accent` | logo, headings, hints, and selection markers |
| `cursor` | current row, and the highlighted row in the `T` picker |
| `selection` | set to the same value as `selected` |
| `statusbar` | status bar background |
| `status_fg` | status bar text |
| `mode_fg` / `mode_bg` | mode chip text / background |
| `pri_a` `pri_b` `pri_c` `pri_d` | priorities A through D |
| `pri_other` | priorities E through Z |
| `project` | `+project` tags |
| `context` | `@context` tags |
| `due` | `due:` date |
| `overdue` | past-due date |
| `today` | date due today |
| `done` | completed tasks |
| `selected` | selected-row background (visual mode) and the active filter |
| `matched` | search-match highlight |

**Per-element overrides** (optional). Each base field above colors many UI
elements at once. To recolor a single element, add its dotted key; any
element you leave out keeps falling back to the base field shown.

| Element key | Colors | Falls back to |
| --- | --- | --- |
| `autocomplete.bg` / `autocomplete.fg` | completion popup row | `panel` / `fg` |
| `autocomplete.sel_bg` / `autocomplete.sel_fg` | selected completion row | `accent` / `bg` |
| `autocomplete.sigil_sel` | `+`/`@` on the selected completion row | `autocomplete.sel_fg` |
| `mode.normal_bg` `mode.insert_bg` `mode.search_bg` `mode.visual_bg` | mode chip in that mode | `mode_bg` |
| `dialog.title` / `dialog.border` | title / border of dialogs and overlays (task editor, command palette, themes, help, share, welcome) | `accent` / `border` |
| `dialog.prompt` | `›` prompt in the task editor | `accent` |
| `filters.projects_heading` / `filters.contexts_heading` | filter panel headings | `project` / `context` |
| `filters.saved_heading` / `filters.saved` | SAVED heading / saved filter names | `accent` |
| `filters.marker` | `▸` on the active filter | `accent` |
| `header.logo` / `header.logo_knot` | header `▶◀` / `▮` | `accent` / `pri_a` |
| `header.sort` | `sort:` label | `accent` |
| `list.cursor_marker` | `▸`/`✓` on the cursor row | `accent` |
| `marker.open` `marker.done` `marker.cancelled` | `[ ]`/`[_]`, `[x]`, `[-]` status markers | `overdue`, `project`, `dim` |
| `marker.info` `marker.important` `marker.question` | `[i]`, `[!]` (and the `[.]` `[..]` `[·]` WIP dots), `[?]` status markers | `pri_d`, `context`, `accent` |
| `list.overdue_text` | body text of open, overdue tasks | default body color |
| `list.cursor_fg` | all text on the cursor row (when set, it replaces token colors there; the Terminal theme uses black on white) | `fg` |

```toml
mode.insert_bg = "#b26fc1"
autocomplete.sigil_sel = "#262626"
```

</details>

## Install

### Homebrew (macOS, Linux)

```sh
brew install tuxedo
```

### Prebuilt binaries

Download the archive for your platform from the [latest release](https://github.com/webstonehq/tuxedo/releases/latest) and put `tuxedo` on your `PATH`.

Targets: `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-apple-darwin`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc`. Each archive ships with a `.sha256` checksum.

### From source

```sh
cargo install --git https://github.com/webstonehq/tuxedo
```

Or clone and build:

```sh
git clone https://github.com/webstonehq/tuxedo
cd tuxedo
cargo build --release
./target/release/tuxedo [FILE]
```

Requires the Rust 2024 edition (recent stable toolchain).

## Usage

`tuxedo` is two things in one binary: an interactive TUI, and a one-shot
command line. With no subcommand it launches the TUI; with a recognized
subcommand it runs the [command line](#command-line-interface) and exits.

```sh
tuxedo [FILE]      # launch the TUI on FILE (created if missing)
tuxedo             # TUI on the default file (see resolution below)
tuxedo --sample    # open the bundled sample file in the temp dir
tuxedo <command>   # run a one-shot CLI command — see "Command-line interface"
tuxedo update      # print upgrade instructions for your install
tuxedo --help
tuxedo --version
```

When a newer release is available, the status bar shows `↑ <version> (tuxedo
update)` next to the version. The check runs in the background, is cached at
`$XDG_CACHE_HOME/tuxedo/latest_version.json` for 24 h, and fails silently
when offline. Set `TUXEDO_NO_UPDATE_CHECK=1` to disable.

### Which file tuxedo opens

Both the TUI and the CLI resolve the todo file the same way, in order:

1. An explicit `FILE` argument (TUI only).
2. `./todo.txt` in the current directory, if it exists — so a project-local
   list takes precedence over your global one. With `--search-up` (or
   `search_parent_dirs = true` in the config), tuxedo instead walks up from
   the current directory to the filesystem root and uses the first
   `todo.txt` it finds — handy when working inside a project's
   subdirectories.
3. `$TODO_FILE`, if set.
4. `$TODO_DIR/todo.txt`, if `$TODO_DIR` is set.
5. Otherwise the TUI shows a first-run prompt — press `c` to create
   `./todo.txt` here, or `s` to open a sample todo.txt in the system temp
   directory so you can poke around without committing to a path. (The
   one-shot CLI is non-interactive: read-only commands such as `ls` list the
   sample, while commands that change the list, `sync-vdir` included, exit
   with an error instead of writing to a throwaway file.)

The archive file is `$DONE_FILE` if set, otherwise a sibling `done.txt` next
to the todo file. A local `./todo.txt` (or the ancestor `todo.txt` found by
`--search-up`) archives into its sibling `done.txt` and ignores `$DONE_FILE`,
unless it is the same file `$TODO_FILE` / `$TODO_DIR` names, in which case
`$DONE_FILE` applies. The file (and any missing parent directories) is created on
first use. These are the same `TODO_DIR` / `TODO_FILE` / `DONE_FILE` variables
todo.txt-cli uses, so an existing `todo.cfg` works as-is.

They are **environment variables**, not `config.toml` keys: tuxedo ignores
them in `config.toml`. To open the same file from any directory, export them
from your shell profile (e.g. `~/.zshrc` or `~/.bashrc`), then open a new
shell:

```sh
export TODO_DIR="$HOME/Documents/todo"
export TODO_FILE="$TODO_DIR/todo.txt"
export DONE_FILE="$TODO_DIR/done.txt"
```

Edits are persisted on every change via atomic write (write `.tmp`, rename).

If the file changes on disk (another editor, a sync client, a script),
tuxedo notices on the next keypress, or within ~250 ms while idle, and
reloads. The keystroke that triggered the reload is consumed — press it
again to act on the fresh state — and the status bar flashes a notice.
An open edit (`e`/`i`) or add-subtask (`N`) dialog keeps its draft and
follows its task to its new line, as long as that exact line still appears
once in the file. If the task was changed, deleted, or now appears more
than once, the draft is kept but Enter won't save it; copy the text and
cancel.

Pressing `A` appends every completed task to a sibling `done.txt` and
removes them from the working file (atomically: `done.txt` is written
before the originals are dropped). `a` toggles the archive view so you
can browse, un-archive, or permanently delete past tasks. Inside the
archive, `fp`/`fc` cycle the projects/contexts found in `done.txt` (with
`space` to select several), `fd` walks its due dates, `/` searches it, and
the sidebar lists `done.txt`'s tags with counts; the list stays grouped by
completion date. The archive keeps its own filter, so the list view's filter
is untouched when you switch back (and vice versa).

## Command-line interface

When the first argument is a recognized subcommand, tuxedo runs a one-shot
command instead of launching the TUI. The surface mirrors
[todo.txt-cli](https://github.com/todotxt/todo.txt-cli/wiki/Usage) — same
commands, aliases, task numbering, and output — so it's a drop-in for scripts
and aliases.

```sh
tuxedo add "Pay rent +home @bank due:2026-07-01"   # or: tuxedo a "..."
tuxedo ls @bank                                     # filter by context
tuxedo do 3                                          # mark task 3 complete
tuxedo pri 3 A                                        # set priority
tuxedo archive                                        # move done tasks to done.txt
tuxedo ls --json | jq .                              # machine-readable output
```

| Command | Aliases | Arguments | Description |
| --- | --- | --- | --- |
| `add` | `a` | `TEXT...` | Add a task (natural-language dates supported, same as the `n` prompt). |
| `append` | `app` | `N TEXT...` | Append text to task `N`. |
| `prepend` | `prep` | `N TEXT...` | Prepend text to task `N`. |
| `replace` | | `N TEXT...` | Replace task `N` entirely. |
| `edit` | `e` | `N` | Open task `N` in `$VISUAL` / `$EDITOR` and save the edited line. Exits non-zero if neither is set, the editor fails or quits with an error (e.g. vim `:cq`), or the result isn't exactly one non-empty line. |
| `pri` | `p` | `N PRIORITY` | Set priority `A`–`Z` on task `N`. |
| `depri` | `dp` | `N...` | Remove priority from the given tasks. |
| `do` | `done`, `complete` | `N...` | Mark tasks complete (recurring tasks spawn their next instance). |
| `del` | `rm` | `N [TERM]` | Delete task `N`, or remove just `TERM` from it. Prompts unless `-f`. |
| `archive` | | | Move completed tasks to the done file. |
| `list` | `ls` | `[TERM...]` | List tasks. `TERM` is `+project`, `@context`, or free text. |
| `listall` | `lsa` | `[TERM...]` | List the todo file and the done file. |
| `listpri` | `lsp` | `[PRIORITY]` | List prioritized tasks (optionally a single priority). |
| `listproj` | `lsprj` | | List all `+projects`. |
| `listcon` | `lsc` | | List all `@contexts`. |
| `sync-vdir` | | `[DIR]` | Two-way sync with a vdir of `.ics` tasks; see [CalDAV sync](#caldav-sync). `DIR` defaults to `vdir` in `config.toml`. |

**Task numbers** are 1-based line numbers in the file, exactly as printed by
`list` — stable regardless of how the list is filtered or sorted. `list`
sorts by the full line (case-insensitive) and prints a `TODO: X of Y tasks
shown` footer, matching todo.txt-cli.

**Options:**

- `-f`, `--force` — skip confirmation prompts (e.g. for `del`).
- `--json` — emit machine-readable JSON instead of text. `list`-style commands
  print an array of task objects; mutating commands print a result object.
  No prompts or footers are written in this mode.
- `-c`, `--color` / `-p`, `--plain` — force colored or plain listings (the
  last one given wins).
- `--dry-run` — `sync-vdir` only: print the planned changes without writing
  anything.

Global flags may appear before the subcommand (`tuxedo -f del 3`). `--` ends
option parsing: everything after it is taken verbatim, so `tuxedo add --
-5C freezer check` keeps `-5C` in the task text. Line breaks and other
control characters in task text are turned into spaces, so one `add` always
writes one line.

**Colors:** when stdout is a terminal, `list`, `listall`, `listpri`,
`listproj`, and `listcon` highlight their output like the TUI: lines take
their priority's color, done tasks are dimmed, and `+projects`, `@contexts`,
`key:value` metadata, and overdue / due-today `due:` dates stand out (a timed
`due:` turns overdue once its time has passed, as in the TUI). Done lines,
including their `pri:` tag, stay uniformly dimmed. Footers and the text itself
are unchanged. Output is plain when piped, with `--json`,
with `-p`, with `TODOTXT_PLAIN=1`, or when `NO_COLOR` is set; `TODOTXT_PLAIN=0`
forces color like `-c`. todo.txt-cli's color variables override the defaults
(`PRI_A`…`PRI_Z`, `PRI_X`, `COLOR_DONE`, `COLOR_PROJECT`, `COLOR_CONTEXT`,
`COLOR_DATE`, `COLOR_NUMBER`, `COLOR_META`), written in its notation, e.g.
`export PRI_A='\033[1;31m'`; an empty value turns that highlight off.

**Add-ons:** tuxedo runs [todo.txt-cli add-ons](https://github.com/todotxt/todo.txt-cli/wiki/Creating-and-Installing-Add-ons)
unchanged. `$TODO_ACTIONS_DIR` is a `:`-separated list of base directories;
when it is unset, tuxedo uses the first existing one of `~/.todo/actions`,
`~/.todo.actions.d`, and `${XDG_CONFIG_HOME:-~/.config}/todo/actions`
(defaulting to `~/.todo/actions`). `tuxedo ACTION [args...]` lowercases
`ACTION` and, in each existing base directory in turn, looks for an
executable `*/ACTION` (in any subdirectory) and then `ACTION`. A broken
symlink with that name is an error. The add-on runs as
`ACTION ACTION [args...]` with `TODO_DIR`, `TODO_FILE`, `DONE_FILE`,
`REPORT_FILE`, `TODO_ACTIONS_DIR`, `TODO_SH` / `TODO_FULL_SH` (the tuxedo
binary) and, with `-f`, `TODOTXT_FORCE=1` exported. Its exit code becomes
tuxedo's.

- As in todo.sh, an add-on named after a built-in todo.sh command overrides
  it; `tuxedo command ACTION ...` always runs the built-in. tuxedo's own
  commands (`help`, `update`, `listaddons`, `command`, `serve`, `sync-vdir`)
  are never overridden.
- `TODO_FILE` / `DONE_FILE` resolve like the built-in commands': `./todo.txt`
  first, or with `--search-up` (or `search_parent_dirs = true`) the nearest
  ancestor `todo.txt`; `TODO_DIR` is that file's directory. Global flags
  (`-f`, `-c`, `-p`, `--search-up`) may precede `ACTION`.
- Any other `ACTION` is only treated as an add-on when no file or directory
  of that name exists in the current directory, so `tuxedo notes.txt` keeps
  opening `notes.txt` in the TUI.
- `tuxedo listaddons` lists the installed add-ons (sorted, de-duplicated) and
  fails when none of the base directories exist.

**Differences from todo.txt-cli:** `do` marks a task complete but does **not**
auto-archive it — completed tasks stay in the file until you run `archive` (or
press `A` in the TUI), matching tuxedo's interactive model. There is no `-d`
config-file flag; configure paths with the environment variables above.

### Agent skill

[`skills/tuxedo-cli`](skills/tuxedo-cli/SKILL.md) is an
[Agent Skill](https://agentskills.io) that teaches AI coding agents (Codex,
Claude Code, …) to drive the CLI safely: pick the right todo file, inspect
with `--json`, act only on unambiguous task matches, confirm bulk changes and
deletions, and verify every change. It activates only when you mention
Tuxedo, and reads the installed binary's `--help` for the command surface.

Download it into the skills directory your agent reads:

```sh
URL=https://raw.githubusercontent.com/webstonehq/tuxedo/main/skills/tuxedo-cli/SKILL.md

# Personal Codex skills
mkdir -p ~/.codex/skills/tuxedo-cli && curl -fsSL -o ~/.codex/skills/tuxedo-cli/SKILL.md "$URL"
# Project-local agent skills
mkdir -p .agents/skills/tuxedo-cli && curl -fsSL -o .agents/skills/tuxedo-cli/SKILL.md "$URL"
# Personal Claude Code skills
mkdir -p ~/.claude/skills/tuxedo-cli && curl -fsSL -o ~/.claude/skills/tuxedo-cli/SKILL.md "$URL"
# Project-local Claude Code skills
mkdir -p .claude/skills/tuxedo-cli && curl -fsSL -o .claude/skills/tuxedo-cli/SKILL.md "$URL"
```

Re-run the command to update. The copy in this repository is the source of
truth.

## Keybindings

Custom normal-mode keybindings can be added in
`${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/keybinds.toml`, a standard TOML
file (older files with unquoted keys, e.g. `open_help = F1`, still load):

The block below lists every rebindable action with the key it ships with —
copy it, then change the keys you care about and delete the rest (anything you
leave out keeps its default). A value is a single key or an array of
alternatives, e.g. `begin_add = ["N", "Ctrl-n"]`.

```toml
[normal]

# Navigation
cursor_down    = ["j", "Down"]
cursor_up      = ["k", "Up"]
cursor_top     = "gg"
cursor_bottom  = "G"
half_page_down = "Ctrl-d"
half_page_up   = "Ctrl-u"

# Editing
begin_add            = "n"
add_subtask          = "N"
begin_edit           = "e"
begin_edit_insert    = "i"
launch_editor        = "E"
open_note            = "o"
# edit_file has no default — the palette's "edit todo.txt in $EDITOR" runs it:
# edit_file = "Ctrl-e"
toggle_complete      = "x"
delete               = "dd"
reschedule           = "r"
cycle_priority       = "p"
move_task_down       = "J"
move_task_up         = "K"
begin_prompt_context = "c"
begin_prompt_github  = "#"
copy_line            = "yy"
copy_body            = "yb"
undo                 = "u"
redo                 = "Ctrl-r"
repeat_last          = "."
begin_prompt_project = "+"
status_next          = ">"
status_prev          = "<"
begin_prompt_status  = "m"

# Filtering, sort, view
begin_search        = "/"
arm_f               = "f"        # leader for the fp / fc / fm / fd / ff / fs / fg chords
pick_project        = "fp"
pick_context        = "fc"
pick_status         = "fm"
pick_due_date       = "fd"
pick_saved_filter   = "ff"
save_current_filter = "fs"
cycle_sort          = "S"
pick_grouping       = "fg"
toggle_group        = "za"
toggle_visual       = "v"
toggle_selected     = "space"
go_list             = "l"
toggle_archive_view = "a"
toggle_calendar_view = "C"
archive_completed   = "A"
toggle_show_done    = "H"
toggle_show_future  = "F"
toggle_show_blocked = "B"
change_week_start   = "W"

# Layout & theme
toggle_left_pane  = "["
toggle_right_pane = "]"
open_theme_picker = "T"
cycle_density     = "D"
toggle_line_num   = "L"
toggle_relative_dates = "R"
# cycle_theme has no default — bind a key to cycle themes without the picker:
# cycle_theme = "Ctrl-t"

# System
open_command_palette = [":", "Ctrl-P"]
open_link            = "Ctrl-O"
open_share           = "s"
open_help            = "?"
open_settings        = ","
escape_stack         = "Esc"
quit                 = "q"
```

Custom bindings are checked before the defaults. The default bindings remain
available unless the same key or two-key chord is bound to another action in
the file. A custom single key also shadows a default chord that starts or ends
with it, and a custom two-key chord shadows the default single key it starts
with. The help overlay (`?`), the command palette, the status-bar hints and the
empty-list hints show the keys that actually fire, including your aliases. A
bare `+` or `-` is a valid key. Action names are snake_case, matching the
names in the command palette where possible: `toggle_complete`, `pick_project`,
`open_theme_picker`, and so on. Key names can be single characters, two-key
chords like `ZZ`, modifier forms like `Ctrl-n` / `Alt-x`, named keys like
`Esc`, `Enter`, `Tab`, arrows, `Page-Up`, `Page-Down`, or `F1` through `F24`.

### Recurrence builder keys

The **↻ REPEAT** overlay owns the keyboard while it is open, so its motions
live in their own `[recurrence]` table and can reuse letters that mean
something else in normal mode:

```toml
[recurrence]
focus_next = ["j", "Down", "Tab"]        # move between interval / unit / mode
focus_prev = ["k", "Up", "Shift-Tab"]
value_next = ["l", "Right", "+", "="]    # change the focused field's value
value_prev = ["h", "Left", "-", "_"]
accept     = "Enter"                     # write the rec: token
cancel     = "Esc"
```

`next_field` / `prev_field` / `increase` / `decrease` / `save` are accepted as
aliases. Two-key chords are not — the overlay has no leader state to arm, so a
chord here is ignored rather than bound to a key that could never fire.

### Navigation

| Key | Action |
| --- | --- |
| `j` / `↓` | next task |
| `k` / `↑` | previous task |
| `gg` | first task |
| `G` | last task |
| `Ctrl-d` / `Ctrl-u` | half-page down / up |

Rows too wide for the list or archive pane end in `…` at the edge; the detail
pane shows the full task.

### Editing

| Key | Action |
| --- | --- |
| `n` | add task |
| `N` | add a [subtask](#subtasks) of the current task |
| `e` | edit current task in Normal mode (see [Edit dialog](#edit-dialog)) |
| `i` | edit current task in Insert mode (see [Edit dialog](#edit-dialog)) |
| `E` | edit current task in `$VISUAL` / `$EDITOR` (must stay one line; quitting with an error, e.g. vim `:cq`, discards the edit) |
| — | edit the whole todo.txt in `$VISUAL` / `$EDITOR` from the command palette ("edit todo.txt in $EDITOR"); the list reloads when the editor exits. Bind `edit_file` in `keybinds.toml` for a key |
| `x` | toggle complete |
| `dd` | delete task |
| `r` | reschedule the due date |
| `p` | cycle priority A → B → C → · ([configurable](#priority-presets)) |
| `J` / `K` | move task down / up within current sort ties |
| `c` | add or remove a context |
| `+` | add or remove a project |
| `#` | add a GitHub issue as `github:123` (type `123` or `#123`) |
| `>` / `<` | move task to the next / previous [status column](#status-columns) (in Visual mode: every selected task; in the calendar, `<` / `>` change month) |
| `m` | set status: pick a column or type a new one; empty clears the tag (in Visual mode: on every selected task) |
| `yy` | copy current line to clipboard |
| `yb` | copy current body only (no priority, dates, projects, contexts, `key:value`) |
| `u` | undo (50 levels) |
| `Ctrl-r` | redo |
| `.` | repeat the last change on the current task, or on every selected task in visual mode |

Movement preserves the active sort: priority mode requires matching priority
and due date, due mode requires matching due date and priority, status mode
requires matching status and priority, and file mode
allows unrestricted movement. Visual selections move in one undoable operation and
must be fully visible within one sort tie. [Subtasks](#subtasks) move only among
their siblings, and a parent takes its subtasks along.

`.` repeats, vim-style, the last of these changes: adding or removing a
project (`+`) or context (`c`), adding a GitHub issue (`#`), stepping the
priority (`p`), toggling complete (`x`), deleting (`dd`) and a visual-mode
reschedule (`r` on a selection). On the current task the repeat adds or
removes exactly as recorded, it never toggles back, and a repeated reschedule
keeps the task's own `due:` time. In visual mode `.` runs the same bulk
operation as the key itself, with its rules: `+` / `c` remove the tag when
every selected task has it, `p` gives the whole selection one priority. Each
`.` is one undo step. Edits (`e`, `i`, `E`) and a single-task `r`, which goes
through the edit dialog, are not repeated.

### Edit dialog

The edit dialog uses vim-style modal editing. Press `i` to edit the current task
starting in **Insert mode** — start typing immediately. Press `e` to start in
**Normal mode** so you can navigate before changing anything. The add prompt
(`n`) also opens directly in Insert mode. Long tasks soft-wrap onto extra rows
so the whole line stays visible; past six rows the input scrolls to follow the
cursor.

The modal keys below apply in Normal mode:

| Key | Action |
| --- | --- |
| `h` / `←` | move cursor left |
| `l` / `→` | move cursor right |
| `0` / `Home` | jump to start of line |
| `^` | jump to first non-blank character |
| `$` / `End` | jump to end of line |
| `w` | jump to start of next word |
| `b` | jump to start of previous word |
| `e` | jump to end of current word |
| `x` | delete character under cursor |
| `dw` | delete to start of next word |
| `cw` | delete to start of next word and enter Insert mode |
| `i` | enter Insert mode before cursor |
| `I` | enter Insert mode at start of line |
| `a` | enter Insert mode after cursor |
| `A` | enter Insert mode at end of line |
| `Esc` (in Insert) | return to Normal mode |
| `Esc` (in Normal) | cancel and close |
| `Ctrl-C` (in Insert or Normal, overlays too) | cancel and close, discarding changes |
| `Enter` (in Insert and Normal) | save |

In Insert mode — and in every other text input (search, prompts, command
palette) — these editing keys work too:

| Key | Action |
| --- | --- |
| `Ctrl-←` / `Ctrl-→` (or `Alt-←` / `Alt-→`, `Alt-b` / `Alt-f`) | jump to previous / next word |
| `↑` / `↓` | jump to start / end of the line (only when no popup such as autocomplete, the `/` menu, or a picker is open — then they move through its entries). In the add/edit dialog, where long tasks wrap over several rows, they first move to the previous / next row, keeping the column; on the first / last row they jump to the start / end of the line |
| `Home` / `End`, `Ctrl-a` / `Ctrl-e` | jump to start / end of the line |
| `Ctrl-w`, `Alt-Backspace` | delete the previous word |
| `Alt-d` | delete the next word |
| `Ctrl-u` / `Ctrl-k` | delete to start / end of the line |

The command palette keeps `↑` / `↓` for moving through its list.

While typing a `+project` or `@context` in Insert mode, a completion popup
lists matching tags: `Ctrl-n` / `Ctrl-p` (or `↓` / `↑`) move, `Tab` accepts and
replaces the whole token. With the cursor in or at the end of an existing tag
(e.g. after `A` on a task ending in `+work`), the popup lists every tag of that
kind, the current one first, so you can swap it for another.

### Date picker

Typing `due:` or `t:` in the dialog (or picking `/due` / `/t` from the slash
menu) opens a calendar. `h`/`j`/`k`/`l` (or the arrows) move the focused day,
`w` / `W` jump one week forward / back and `m` / `M` one month forward / back
from the focused date, `t` and `T` jump to today and tomorrow, `x` clears the
date, `Enter` writes it and `Esc` cancels.

### Filtering, sort, view

| Key | Action |
| --- | --- |
| `/` | search (a `due:` term filters by date range; see [todo.txt format](#todotxt-format)); the search line shows while typing even with the status bar hidden |
| `fp` | filter by project (`j` / `k` cycles, `space` keeps the current one and adds more, `Enter` keeps, `Esc` clears) |
| `fc` | filter by context (`j` / `k` cycles, `space` keeps the current one and adds more, `Enter` keeps, `Esc` clears) |
| `fm` | filter by status (`j` / `k` cycles in board order, `space` keeps the current one and adds more, `Enter` keeps, `Esc` clears) |
| `fd` | filter by due date, starting at the cursor task's due date or today (`j` / `k` ±1 day, `J` / `K` next / previous date with tasks, `Esc` clears); a timed `due:` matches on its date; `n` seeds `due:` in the new task |
| `ff` | pick a saved search (`j` / `k` cycles, `Enter` keeps, `Esc` reverts) |
| `fs` | save the active `/`-search as a named filter |
| `S` | cycle sort: priority → due → status → file order |
| `fg` | pick the list grouping: follow sort (default), none, priority, due date, status |
| `za` | collapse / expand the group the cursor is in, or the cursor's [subtasks](#subtasks) |
| `v` | enter visual / multi-select; `space` toggles a row |
| `x` / `dd` / `.` (in visual) | bulk-complete / bulk-delete / repeat the last change on the selection |
| `yy` / `yb` (in visual) | copy selected lines / bodies |
| `+` / `c` / `p` / `r` / `#` (in visual) | toggle a project / toggle a context / set priority / reschedule / add a GitHub issue on every selected task, as one undo step. `+` and `c` remove the tag when every selected task already has it, otherwise add it to the ones missing it |
| `l` | list (default) view |
| `a` | toggle archive view |
| `C` | toggle [calendar view](#calendar-view) |
| `A` | archive completed tasks → `done.txt` |
| `B` | toggle showing [blocked tasks](#dependencies) in the main list |
| `H` | toggle showing done tasks in the main list |
| `F` | toggle showing tasks whose threshold date (`t:`) is still in the future |
| `W` | toggle the week start (Sunday / Monday) |
| `o` | open the current task's `note:<path>` in `$VISUAL` / `$EDITOR`, creating it if needed |

By default the list groups by the active sort: priority sort under
`PRIORITY A`, `PRIORITY B`, … headers, due sort under due-date buckets, file
order ungrouped. `fg` picks a grouping independent of the sort (tasks keep the
sort's order inside each group) and saves it as `group_by` in `config.toml`.
In a grouped list, done tasks shown with `H` gather in a `DONE` group at the
bottom. `za` folds the cursor's group into a single `[+] N hidden` row, like
a vim fold; the cursor can rest on that row, and `za` there unfolds it. A
fold drops its hidden tasks from a visual selection, and changing the grouping
unfolds everything.

While a `+project`, `@context`, or status filter is active, `n` seeds the add prompt
with the matching tags so a task added under a filter stays in view —
backspace to drop them. A `/`-search filter seeds nothing.

With several projects selected (`space` in `fp`, or clicking more than one in
the sidebar), a task shows when it has any of them; contexts work the same
way, and a task must match both a selected project and a selected context
when both are set. The header lists every selected tag (`+work|+home`), and
`n` seeds the new task with all of them.

### Calendar view

`C` opens a month grid of tasks by `due:` date, one square per day, columns
starting on the configured `week_start`. Each square lists as many tasks as
fit (a timed `due:` leads with its time) and a `+N` count for the rest; today
and overdue days use the theme's today / overdue colors. The grid follows the
list's visibility: the selected `+project` / `@context` filters and an `fd`
due-date filter apply, done tasks show only with `H`, and the show-future /
show-blocked toggles count too (a `/`-search does not). The detail sidebar
lists the selected day's tasks with their due times; dates there follow
`date_format` and, with `R`, relative dates.

| Key | Action |
| --- | --- |
| `h` / `l`, `←` / `→` | previous / next day (a count repeats, e.g. `3l`) |
| `k` / `j`, `↑` / `↓` | previous / next week |
| `<` / `>`, `Page-Up` / `Page-Down` | previous / next month |
| `t` | jump to today |
| `Enter` | back to the list, filtered to the selected day (like `fd`) |
| `Esc` / `C` | back to the list |

These keys are fixed rather than set in `keybinds.toml`, and only apply inside
the calendar; `l` moves right inside the grid instead of switching to the list.
Task actions such as `x`, `e` or `.` are unavailable in the calendar: press
`Enter` to work on a day's tasks in the list.

### Layout & theme

| Key | Action |
| --- | --- |
| `[` | toggle filter sidebar |
| `]` | toggle detail sidebar |
| `T` | open theme picker |
| `D` | cycle density: compact → comfortable → cozy |
| `L` | toggle line numbers |
| `R` | toggle relative dates (`due:tomorrow`, `t:3d ago`) |

### System

| Key | Action |
| --- | --- |
| `:` / `Ctrl-P` | command palette |
| `s` | share capture QR (phone PWA) |
| `?` | help overlay (scrolls with `j` / `k`, `Ctrl-d` / `Ctrl-u`, `g` / `G` when the terminal is too short) |
| `,` | settings overlay (scrolls with `j` / `k`, `Ctrl-d` / `Ctrl-u`, `g` / `G` when the terminal is too short) |
| `Ctrl-O` | open the current task's link in your browser (see [Links](#links)) |
| `Ctrl-Z` | suspend to the shell (Unix; resume with `fg`) |
| `q` | quit |

Two-key chord prompts (`gg`, `dd`, `yy`, `yb`, `fp`, `fc`, `fm`, `fd`, `ff`, `fs`,
`fg`, `za`) show a `g…` / `d…` / `y…` / `f…` / `z…` indicator in the status-bar mode
chip while the leader is armed. The leader has no time limit: it waits for the
next key. While it is armed, the
status-bar hints list the keys that can follow it and what they do (e.g.
`p filter by project · c filter by context · m filter by status · …` after
`f`), including chords you define in `keybinds.toml` (a custom `wp` shows up
after `w`, a key with no default binding) and leaving out chords a custom
binding shadows. Entries that don't
fit a narrow terminal are dropped and marked with `…`. The list disappears
when the chord completes or when any other key cancels it; `Esc` cancels
without doing anything else, while another key both cancels and does its own
action (`f` then `j` moves down).

Copy uses the OSC 52 terminal escape, so it works locally and over SSH on
any terminal that supports it (kitty, alacritty, wezterm, iTerm2, foot,
modern xterm; tmux when `set -g set-clipboard on`). Older terminals will
silently ignore the keystroke.

## todo.txt format

Standard [todo.txt](https://github.com/todotxt/todo.txt) lines:

```
(A) 2026-04-28 Call dentist @phone +health due:2026-05-08
```

- `(A)` — priority, A through Z (omit for none). Completing a task moves its
  priority into a `pri:A` tag (a done `x` line carries no `(A)`); reactivating
  it turns the tag back into `(A)`. Done tasks can't be re-prioritized: press
  `x` in the TUI to reactivate first
- `2026-04-28` — creation date in ISO 8601
- `+project` — project tag
- `@context` — context tag
- `key:value` — extension; `due:YYYY-MM-DD` is recognized for sort and
  due-bucket grouping in the list view. `note:<path>` is recognized by the
  note action (`o`): relative paths resolve under `notes_dir`, then
  `$NOTES_DIR`, then `~/notes`. `link:<url>` is opened by `Ctrl-O` (see
  [Links](#links)). Keys you'd rather not see can be hidden from the rows via
  [`hide_keys`](#hiding-keyvalue-tags)
- `due:YYYY-MM-DDTHH:MM` — a due date with an optional 24-hour time, e.g.
  `due:2026-07-01T14:30`. Timed tasks sort by time within their day, ahead of
  date-only tasks due the same day, and turn overdue (red) once the time has
  passed. Grouping, `due:` search ranges, and `t:` thresholds use the date
  part. Recurrence, `r` reschedule, and the calendar picker keep the time when
  they change the date
- `due:` in the `/`-search box also accepts a range, using the same offset
  grammar as `rec:` and `t:`: `due:+1w` matches anything due between today
  and 7 days from now, `due:-3d` matches anything due between 3 days ago and
  today (both bounds inclusive). The sign defaults to `+` when omitted, so
  `due:1w` and `due:+1w` mean the same thing. Units are `d` (days), `b`
  (business days), `w` (weeks), and `m` (months). Only the first `due:` term
  in a search is used this way; the rest of the query is matched as free text
  against the task body, same as before
- `rec:[+]N{d,b,w,m,y}` — recurrence; on completion (`x`), tuxedo inserts
  a fresh copy of the task with `due:` advanced by `N` days, business
  days (Mon–Fri), weeks, months, or years. The `+` prefix means
  *strict* recurrence anchored to the previous due date (e.g.
  `rec:+1m` for monthly rent on the 15th); without it, the new due is
  computed from the completion date (e.g. `rec:1w` for "water plants
  one week after I last did"). An absolute threshold (`t:YYYY-MM-DD`) moves
  with it: it keeps its distance to `due:`, or, when the task has no
  `due:`, advances by the same interval (from the old threshold for strict
  recurrence, from the completion date otherwise). Relative thresholds
  like `t:-3d` already follow `due:` and are copied unchanged.

Completed tasks are prefixed with `x ` and a completion date:

```
x 2026-05-05 2026-05-01 Submit expense report +work
```

Recurring example:

```
2026-05-09 Pay rent due:2026-05-15 rec:+1m
```

Pressing `x` on the line above marks the original complete *and* inserts
`2026-05-09 Pay rent due:2026-06-15 rec:+1m`. `u` undoes both at once.

### Dependencies

tuxedo follows [topydo](https://github.com/topydo/topydo)'s convention, so
files stay interchangeable:

- `id:N` goes on the task that has dependencies. Only the first `id:` on a
  line counts.
- `p:N` goes on each task it depends on. A task can carry several `p:` tags
  when it is a prerequisite of more than one task.
- A task is **blocked** while any task that is not done carries a `p:`
  pointing at its `id:`. Completing (or deleting) the last one unblocks it.

IDs are short: an integer or a slug you write yourself.

```
Ship release id:1
Write changelog p:1
Tag the build p:1 p:2
Publish docs id:2
```

Here `Ship release` stays blocked until both `Write changelog` and `Tag the
build` are done, and `Publish docs` until `Tag the build` is done.

Blocked tasks show dimmed in the list. Press `B` (or set
`show_blocked = false` in the [config](#configuration)) to hide them
instead. Tasks in a dependency cycle (`A id:1 p:2`, `B id:2 p:1`) block
each other, so with `show_blocked = false` every task in the cycle is
hidden until you complete one of them.

### Subtasks

Subtasks are [dependencies](#dependencies) shown as a tree: a task with
`p:N` is a subtask of the task with `id:N`, which stays blocked until every
subtask is done. No new tags, so the file stays readable by topydo and plain
todo.txt tools.

Press `N` on a task to add a subtask of it. The add dialog opens as
`ADD SUBTASK`; on save the new task gets `p:N`. A parent without an `id:`
first gets the smallest number no task uses as an `id:` or `p:`, in the same
undo step as the new subtask, so one `u` removes both changes.

```
Ship release id:1
Write changelog p:1
Tag the build p:1
```

renders as

```
Ship release id:1
└ Write changelog p:1
└ Tag the build p:1
```

How the list places subtasks:

- A subtask sits directly under its parent, indented with `└`, and deeper
  levels indent further. The parent is the task owning the `id:` of the
  subtask's first `p:` that matches a task in the list.
- The parent keeps its own place in the active sort; its subtasks are ordered
  by the same sort among themselves.
- In a grouped list, subtasks stay with their parent's group even when their
  own priority or due date belongs to another group.
- When the parent isn't in the list (filtered out, done and hidden, or
  blocked and hidden with `B`), its subtasks show as ordinary tasks. So do
  tasks in a `p:` cycle.

`za` folds subtasks like a vim fold: on a task with subtasks it hides them
behind a `[+N]` marker, on a subtask it folds the subtask's parent, and on a
folded parent it unfolds. Anywhere else `za` folds the group as before.
Folds last for the session, and adding a subtask unfolds its parent.

To complete a parent automatically along with its last open subtask, set
[`complete_parent_with_subtasks`](#completing-parents-with-subtasks).

## Natural-language add

Press `n` to open the add prompt. Type the task in plain English. When the
buffer contains recognized phrases (dates, weekdays, recurrence, project /
context names, priority), pressing Enter rewrites the draft into canonical
todo.txt — review or tweak it, then Enter again to save.

| What you type | What lands in the draft |
| --- | --- |
| `Pay rent monthly on the first of the month, show the todo 3 days before the due date. It's part of project home and context bank` | `Pay rent +home @bank due:2026-06-01 rec:+1m t:-3d` |
| `Buy milk tomorrow` | `Buy milk due:2026-05-12` |
| `Standup tomorrow at 9am` | `Standup due:2026-05-12T09:00` |
| `Call mom every week starting Friday for project family` | `Call mom +family due:2026-05-15 rec:+1w` |
| `Submit timesheet every other friday show 1 day before` | `Submit timesheet due:2026-05-15 rec:+2w t:-1d` |
| `Daily standup high priority` | `(A) standup rec:+1d` |
| `Annual review April 15 +work @office` | `Annual review +work @office due:2027-04-15` |

Recognized vocabulary:

- **Dates** — `today`, `tonight`, `tomorrow`, `yesterday`, weekdays (`monday` / `mon` …), months (`april 15`, `15th of april`, `the 15th of june`), `in 3 days`, `the first of the month`, `15th of next month`, optionally after `on`, `by`, `due`, `before`, `until` or `starting`. An ISO date like `2026-05-15` needs one of those words in front (`Party on 2027-01-05`) or must lead the line (see below); otherwise it stays text (`Party 2027-01-05`) unless the line holds another phrase tuxedo reads. A bare number needs the month (`the 15 of the month`), or must follow `by`, `due`, `before` or `until` at the end of the phrase (`Pay by the 5`, `Pay due on the 5`): `the 2 drafts` has no date.
  - Only the first date in the line is used; a later one stays in the text (`gym mon wed fri` is due Monday).
  - `mon`, `wed`, `sat`, `sun` and `may` are also ordinary words. They are dates after a date word (`on sat`, `by may 5`) or before another weekday (`gym mon wed`), and never right after `the`, `a`, `an` or a possessive like `my` (`Ask the Sat tutor`, `Move pots into the sun`). Otherwise they count only when the line has no other date (`Buy Sun cream tomorrow` is due tomorrow), and then only:
    - at the end of the phrase (`Picnic sat`);
    - before `at` and a time (`Call mom sun at noon`, `Meeting mon at 9`);
    - before `with`, `at` or `for`, except as the task's first word or for `sat` and `sun` (`Lunch wed with Sam` is a date; `wed at the church` and `We sat with Bob` are not);
    - when capitalised, except as the task's first word (`Dentist Wed`; `Mon ami called` has no date), though `May` before a day may lead (`May 15 dentist appointment`).
  - The task's first word is the first one after a leading `(A)`, creation date and `+project` / `@context` tags (`@work Mon ami called` has no date).
  - A bare `the 15th` or `the first` must end the phrase (`Pay rent on the 15th`). After `by`, `due`, `before` or `until`, alone or stacked with `on` (`due on`), it may also be followed by `with`, `at` or `for` (`Submit taxes due on the 15th with receipts`). Any other word after it keeps it text: `Work on the second draft` and `Plant bulbs before the first frost` have no date.
  - A date at the very start (after an optional `(A)`), today or earlier, is the task's creation date (`2026-05-01 Buy milk tomorrow`); with nothing else to parse, the line is saved as typed. A future date there is the due date (`2026-12-24 Christmas party`), and since it comes first, a later date phrase stays in the text (`2026-12-24 party tomorrow` is due 2026-12-24).
- **Times** — `at 3pm`, `at 9:30am`, `at 7 pm`, `at 15:30`, or a bare `3pm`. A time with no date means today. A bare 24-hour time needs `at` so numbers like scores stay in the body.
- **Recurrence** — `daily`, `weekly`, `biweekly`, `monthly`, `yearly`, `annually`, `every monday`, `every 2 weeks`, `every other friday`, `every business day`.
- **Threshold** — `show 3 days before due`, `2 weeks before due`.
- **Projects / contexts** — prose form `project home` and `context bank`, or the standard `+home` / `@bank` sigils.
- **Priority** — `high priority` → A, `medium priority` → B, `low priority` → C, or `priority A`.

Parsing is rule-based and runs locally — no network calls, no API key. If
the buffer already contains a `due:`, `rec:`, or `t:` token, tuxedo assumes
you've typed canonical form and saves it directly on the first Enter. A done
line (`x 2026-05-01 …`) is never rewritten, so its dates stay put.

## Phone capture

Press `s` to start a tiny capture server on your machine's LAN address and
display a QR code for it. Scan it from your phone — any modern browser — to
get a minimal PWA you can install to your home screen. Type a task, tap
Add, and within a tick it shows up in your task list.

Captures never touch `todo.txt` directly. They land in a sibling
`inbox.txt`, which tuxedo drains on every external-change poll: each line
is run through the same natural-language pipeline as the `n` add prompt,
given a creation date if missing, and merged into `todo.txt` as a single
undoable batch (`u` rolls back the whole drain at once).

That makes `inbox.txt` a general capture endpoint, not just a PWA backend.
Anything that can append a line works as a producer:

```sh
echo "Refill prescription tomorrow" >> ~/notes/inbox.txt
echo "Call dentist due:2026-06-01" >> ~/notes/inbox.txt
```

Shell aliases, iOS Shortcuts writing to a synced folder, cron jobs,
email-to-file gateways — pick your producer. As long as it appends a line
to the sibling `inbox.txt`, tuxedo picks it up.

In the PWA each line of the text box is one capture (at most 50 per
submit). Since `#` lines in `inbox.txt` are comments, a capture starting
with `#` is refused with an error instead of being silently dropped.

The server:

- Binds on first `s` press and stays up for the rest of the session.
  Subsequent `s` presses just re-show the QR; any key dismisses the
  overlay.
- Listens on `0.0.0.0:<port>` so phones on the same WiFi can reach it.
  The port is OS-assigned on first use and persisted to `config.toml` so
  phone bookmarks survive across sessions. When that port is busy (for
  example `tuxedo serve` holds it for another todo file), the server binds
  a random port for this session only and says so: `port N busy; serving
  on :M for this session only`. The persisted port is kept.
- Gates every protected route on a 64-character hex token baked into the
  URL path. The token is generated once, persisted to `config.toml`, and
  compared in constant time.
- Speaks plain HTTP — **trusted networks only.** On a shared or public
  WiFi anyone passive-sniffing can recover the token. To rotate, delete
  `share_token` from `config.toml` and press `s` again.
- Serves at most 32 connections at once, and at most 8 from any one LAN
  device. Beyond that it answers `503` with `Retry-After: 1`: the PWA's
  task list retries once a second later, and a refused Add shows an error
  and keeps your text.

Drains from tuxedo-managed producers are crash-safe: the capture server
holds the same advisory lock as the TUI's rename-and-merge, and any
staging file left over from an interrupted drain is replayed on the
next session. Plain shell appends are useful for lightweight capture,
but they do not take that lock; use the capture server or the same lock
if a producer must be serialized with the TUI drain.

The lock is a `flock` on `inbox.txt.tuxedo-lock` next to `todo.txt`. The
file is transient: it exists only while a drain or capture append holds
the lock and is unlinked before release, so nothing is left behind after
tuxedo exits. A producer taking the same lock should re-check after
locking that the file it holds is still the one at that path (same
inode) and retry otherwise. On Windows the lock file is not removed.

### Without the TUI

`tuxedo serve` runs the same capture server headless, for an always-on
machine (a home server, or anything reachable over Tailscale/VPN):

```sh
tuxedo serve          # foreground: prints the URL and QR, runs until Ctrl-C
tuxedo serve start    # same, detached in the background; prints the URL and QR, then returns
tuxedo serve status   # running? prints the URL (exit 0 if running, even if not responding; 1 if not)
tuxedo serve stop     # stop the background server
```

It captures into the same file the one-shot commands use (`./todo.txt`, or
with `--search-up` / `search_parent_dirs = true` the nearest ancestor
`todo.txt`, then `$TODO_FILE` / `$TODO_DIR/todo.txt`) and reuses the
`share_token` / `share_port` from `config.toml`, so a phone bookmark from `s`
keeps working. With no TUI to drain `inbox.txt`, the headless server merges
it into `todo.txt` itself every second — same pipeline and lock as the TUI,
with the `before_mutation` hook able to veto each captured task and the `after_mutation`
hook run after it — so tasks show up without opening tuxedo. `serve` is a
tuxedo command, so a todo.txt-cli add-on named `serve` never shadows it.

The running server holds a lock on
`${XDG_STATE_HOME:-$HOME/.local/state}/tuxedo/serve.lock` for its whole life
and is recorded in `serve.pid` beside it; a background server logs to
`serve.log` there too (truncated on each `serve start`). One headless server
runs per user at a time: a second `serve` / `serve start` fails fast while the
lock is held. A server that holds the lock but doesn't answer within half a
second is reported as "not responding" by `status` (still exit 0) and is still
stopped by `stop`. Pressing `s` in a TUI on the same file shows the running server's QR
instead of starting a second one; a TUI on a different file binds its own.
On Windows the background server is started as a detached process and
stopped with `taskkill`.

## CalDAV sync

Tuxedo doesn't talk to CalDAV servers itself. `tuxedo sync-vdir` syncs
todo.txt with a *vdir* — a local directory holding one `.ics` file per task —
and [pimsync](https://pimsync.whynothugo.nl/) (or its predecessor
[vdirsyncer](https://github.com/pimutils/vdirsyncer)) syncs that directory
with your server.

1. Set up pimsync with a `caldav` storage for your server and a
   `vdir/icalendar` storage for the local copy, paired together:

   ```text
   storage tasks_local {
       type vdir/icalendar
       path ~/.local/share/calendars
   }
   storage tasks_remote {
       type caldav
       url https://dav.example.com/
       username me
       password {
           cmd pass show dav.example.com
       }
   }
   pair tasks {
       storage_a tasks_local
       storage_b tasks_remote
       collections all
   }
   ```

   Each collection (task list) becomes a subdirectory of `path`; that
   subdirectory is the vdir tuxedo syncs with.

2. Point tuxedo at the task list and hide the `uid:` tags it adds:

   ```toml
   vdir = "~/.local/share/calendars/tasks"
   hide_keys = "uid"
   ```

3. Sync in this order, e.g. from cron or a shell alias:

   ```sh
   pimsync sync && tuxedo sync-vdir && pimsync sync
   ```

Run `tuxedo sync-vdir --dry-run` first to see what would change; add `--json`
for machine-readable output.

The first sync adds a `uid:` tag to every task: that's how a line stays linked
to its `.ics` file across edits. Each task maps to a VTODO like this:

| todo.txt | VTODO |
| --- | --- |
| description (without tags; tags and links another app put in the summary stay in it) | `SUMMARY` |
| `(A)` / `(B)` / `(C)`–`(Z)`, or `pri:X` on a done line | `PRIORITY` 1 / 5 / 9 (from other apps: 1–4 → `A`, 5 → `B`, 6–9 → `C`) |
| `due:` / `due:YYYY-MM-DDTHH:MM` | `DUE` as a DATE / a floating local DATE-TIME (`DTSTART` follows its value type) |
| `t:` (absolute dates only) | `DTSTART` |
| `x` and the done date | `STATUS:COMPLETED` and `COMPLETED` |
| creation date | `CREATED` |
| `+project` / `@context` | `CATEGORIES` (`project`, `@context`) |
| `rec:Nd`/`Nw`/`Nm`/`Ny`, `rec:1b` | `RRULE` (daily/weekly/monthly/yearly, weekdays) |

The whole line is also stored in an `X-TUXEDO-LINE` property, so notes, `id:`
links, and other tags survive the round trip: when another app edits a task,
only the fields it changed are rewritten on the line (a changed summary moves
the line's tags after the new text). On the other side, properties tuxedo
doesn't map — alarms, descriptions, a recurrence rule it can't express — are
left untouched when tuxedo updates an `.ics` file. A `DUE` in UTC is read as
local time; a `DUE` with a `TZID` is read as its wall-clock time. Completing
a task in another app keeps its priority as a `pri:X` tag, like `x` does, and
reopening it there restores `(X)`. Tags tuxedo doesn't map (`status:`, `id:` /
`p:` subtask links, `updated:`, `note:`) stay on the line.

`sync-vdir` finds todo.txt like the other commands (`./todo.txt` first, or the
nearest ancestor with `--search-up` / `search_parent_dirs = true`). Its
todo.txt write goes through the [`before_mutation` hook](#pre--and-post-commit-hooks)
as one `update`; a veto aborts the sync before any `.ics` file or sync state is
written. Like `serve`, it is a tuxedo command, so an add-on can't shadow it.

Every sync compares both sides against the state of the previous sync, kept
in `${XDG_STATE_HOME:-~/.local/state}/tuxedo/vdir/`:

- A task changed on one side is copied to the other.
- A task changed on both sides is a **conflict: todo.txt wins** and its
  `.ics` file is overwritten. Conflicts are listed in the output.
- A task deleted on one side and unchanged on the other is deleted on the
  other side too. If it was changed on the other side, it is restored.
- A new task on either side is created on the other.
- Tasks archived to `done.txt` are pushed one last time as completed and then
  left on the server, so other apps keep the history. Later edits to them in
  other apps aren't imported.
- An `.ics` file that can't be read (not UTF-8, a duplicate `UID`, an
  incomplete VTODO) is skipped with a warning, and its task is left alone on
  both sides until the file can be read again. An unreadable `done.txt` aborts
  the sync.
- If one side is empty while tasks are linked (an unmounted vdir, a truncated
  todo.txt), the sync stops instead of deleting every task on the other side.

Completing a recurring task in tuxedo spawns its next occurrence, which keeps
the `uid:` (and so the same server task, with the new due date and time and a
shifted `t:` threshold, so `DUE` and `DTSTART` move together); the completed
copy gets a fresh `uid:` and syncs as its own completed task. Completing it in
another app just marks the line done.

## Configuration

Persisted to `${XDG_CONFIG_HOME:-$HOME/.config}/tuxedo/config.toml`. Cycling
theme, density, or sort, and toggling sidebars / line-numbers / done-visibility
all update the file. It is standard TOML, and tuxedo's writes update it in
place: your comments, key order, and keys tuxedo doesn't know are kept. Unknown
keys are ignored, so older binaries don't break on newer files. A config from
an older tuxedo that isn't valid TOML (e.g. `theme = Muted Slate` without
quotes) still loads. tuxedo then rewrites it as TOML on load, quoting only the
keys and values that need it, and keeps the original as `config.toml.bak`
(`config.toml.bak.1`, … if that name is taken). A file that can't be converted
without changing what it means (e.g. a repeated key) is left as is, and
settings changed in the app aren't saved to it until you fix it. `vdir` sets
the default directory for [`tuxedo sync-vdir`](#caldav-sync).

[`docs/config.example.toml`](docs/config.example.toml) lists every key with
its meaning and default — copy the lines you want to change. Which todo file to
open is set by [environment variables](#which-file-tuxedo-opens), not here.

**Hot-reload.** Edits to `config.toml` are picked up while the TUI is running —
change the theme, density, sort, layout, saved filters, or any other field and
the UI updates within ~200 ms. Parse failures (e.g. a typo mid-edit) leave the
running config intact and flash a warning in the status bar.

Two additional keys, `share_token` and `share_port`, are written by the
[phone capture](#phone-capture) server on first use. Treat `share_token`
as a secret — anyone who has the value and LAN reach can append to your
inbox. Delete the key from `config.toml` to rotate it on the next `s`
press.

New config files are created readable only by you (`0600`), and later
writes keep the file's permissions.

`group_by` sets the list grouping (also chosen with `fg`): `auto` follows the
sort, or `none`, `priority`, `due`, `status`.

```toml
group_by = "priority"
```

### Pre- and post-commit hooks

Set `hook.after_mutation` to an absolute executable path. Tuxedo runs it
directly, without a shell, after task files change: once per CLI command
(so `tuxedo done 1 2` runs it once, after both tasks are done) and once per
key press in the TUI, and once per inbox merge by the headless
`tuxedo serve` (as `create`).

```toml
hook.after_mutation = "/home/me/.config/tuxedo/hooks/todo-ledger-lint"
```

The hook runs from the live todo file's parent directory with no task content
in its arguments. It receives:

```text
TUXEDO_HOOK_EVENT=create|update|complete|archive|delete|uncomplete|undo|redo|unarchive
TUXEDO_ROOT=/absolute/parent/of/todo.txt
TUXEDO_TODO_FILE=/absolute/path/to/todo.txt
TUXEDO_DONE_FILE=/absolute/path/to/done.txt
```

When several mutations happen in one command, `TUXEDO_HOOK_EVENT` is the last
one's event.

The hook's stdin, stdout and stderr are connected to `/dev/null`. Tuxedo waits
for the hook process itself (not for jobs it starts in the background) for up
to 5 seconds, then kills it. A failing or killed hook does not roll back the
mutation: the TUI shows a warning, and a one-shot CLI command writes a
diagnostic to stderr and exits with status `1`.

A hook may rewrite `todo.txt` or `done.txt` (for example, a linter). Tuxedo
loads the rewritten files right after the hook exits, without the "file
changed on disk" reload, and undo history is kept: undo reverts your change
together with the hook's rewrite of it. Until tuxedo has loaded the hook's
rewrite, other tuxedo processes writing the same `todo.txt` (another TUI, a CLI
command, `tuxedo serve`'s inbox drain) wait, so their changes are never mistaken
for the hook's. They wait on an advisory lock, `todo.txt.tuxedo-lock` next to
`todo.txt`, which like the inbox lock exists only while held (on Windows it is
not removed). A tuxedo command run by the hook itself does not wait.

Set `hook.before_mutation` to an absolute executable path to check a change
before it is written. It runs the same way (no shell, same directory, same
environment, 5 second limit), with `TUXEDO_HOOK_EVENT` naming the pending
event, before every mutation, including each task merged from the inbox.

```toml
hook.before_mutation = "/home/me/.config/tuxedo/hooks/guard"
```

or, as a `[hook]` table next to `after_mutation`:

```toml
[hook]
before_mutation = "/home/me/.config/tuxedo/hooks/guard"
after_mutation = "/home/me/.config/tuxedo/hooks/after"
```

Its stdin is the affected task lines as they are before the change, one per
line: the lines being completed, deleted, edited or archived, the new line for
a create, and the lines an undo or redo would change. Exit `0` lets the change
proceed. Any other exit, a hook that cannot start, or one killed at the time
limit vetoes it (for inbox captures, see below): nothing is written and no undo step is recorded; a vetoed
undo or redo stays available to retry. The TUI shows `blocked by hook: `
followed by the first line the hook wrote to stderr; a CLI command prints the
same to stderr and exits with status `1`.
Each inbox capture is checked on its own: vetoed captures are moved to
`inbox.rejected.txt` next to `todo.txt` (one task line each) and the rest are
merged; if the hook can't run (cannot start, killed at the time limit) nothing
is merged and the captures stay pending for the next drain. For example, to
refuse deleting tasks
tagged `lock:yes`:

```sh
#!/bin/sh
if [ "$TUXEDO_HOOK_EVENT" = delete ] && grep -q 'lock:yes'; then
  echo "task is locked" >&2
  exit 1
fi
```

When a `before_mutation` hook starts a background job, redirect the job's stdin
(`cmd </dev/null &`). A background job that keeps the hook's stdin open is
killed (with the hook's whole process group, on Unix) if it hasn't drained it
within half a second of the hook exiting — this only happens when the affected
lines exceed the pipe buffer (typically 64 KiB).

Saved searches (created with `fs`) are written one per line as
`filter.<name> = "<query>"`, where `<query>` is the `/`-search needle. They
round-trip as plain text, so you can add, rename, or delete them by editing
`config.toml` directly; a repeated `filter.<name>` keeps the last value, and
`<name>` may not contain `=`.

Task-note actions resolve relative `note:<path>` tokens under `notes_dir`.
If `notes_dir` is not set, tuxedo falls back to `$NOTES_DIR` and then
`~/notes`. `o` opens the linked note; when the task has none, it creates one
under `projects/tuxedo-tasks/` using a small Markdown template and appends the
generated `note:<path>` token to the task.

```toml
notes_dir = "~/notes"
```

### Filters sidebar

The sidebar lists projects and contexts with the most open tasks first. To
list them alphabetically (case-insensitive) instead, set:

```toml
filter_order = alpha
```

The `fp` / `fc` pickers step through tags in the same order. `count` is the
default.

`filter_sections` sets the order of the sidebar sections — useful when a long
project list pushes the others off screen:

```toml
filter_sections = saved, projects, contexts, statuses
```

Sections are `saved`, `projects`, `contexts`, and `statuses`. Unknown or
repeated names are ignored and any section you leave out is appended in the
default order (`projects, contexts, statuses, saved`). Both settings are config-only and hot-reload
like every other field.

### Priority presets

`p` cycles the selected task's priority. The ring defaults to
`A → B → C → none`; set `priorities` to pick your own letters and order:

```toml
priorities = "A, C, E"
```

Entries are single A-Z letters, case-insensitive and comma-separated; the
array form `priorities = ["A", "C", "E"]` works too.
Anything else is dropped, repeats are ignored, and an empty or wholly
unusable list falls back to `A, B, C`. The same ring drives the create/edit
dialog's **PRIORITY** chooser, so the letters you configure are the ones it
offers — a long ring scrolls to keep the cursor in view.

A task whose priority is not in your ring — say a `(Z)` that arrived from
another tool — is cleared by `p`, just like the last preset; press `p` again
to start the ring from the first preset.

The setting is config-only (no in-app toggle) and hot-reloads like every
other field.

### Status columns

A `status:<value>` tag puts a task in a board column (backlog, todo, in
progress, …). It is an ordinary todo.txt tag, so other clients keep working.
`S` cycles to the `status` sort (or set `sort = status`), which groups the
list under one header per column; inside a column tasks sort by priority.

```toml
statuses = backlog, todo, in progress, in review, done
default_status = backlog
done_status = done
hide_keys = status
```

| Key | Meaning |
| --- | --- |
| `statuses` | Column order. Defaults to `backlog, todo, in_progress, in_review, done`. Spaces become `_`, since a value is one token. |
| `default_status` | Column untagged tasks show under. Display-only: nothing is written until you move the task. Unset puts them in a trailing `NO STATUS` group. |
| `done_status` | The column that means done. Defaults to `done` with the built-in `statuses`, unset when you set your own. |

With `done_status` set, completion and status stay in sync: `x` completes a
task and moves it to `done_status`; `x` on a task there reopens it into the
previous column; moving a task into that column completes it, and moving a
done task out reopens it. Each is one line rewrite and one undo step.
Without `done_status`, `x` and `status:` are independent. The CLI's `do`
applies `done_status` too. When completing a recurring task spawns its next
instance, the new instance has no `status:` tag, so it starts in
`default_status` (or `NO STATUS`) like any new task.

Values found in the file but missing from `statuses` show after the
configured columns, alphabetically. A new value typed into the `m` prompt is
appended to `statuses` in `config.toml`. `>` / `<` step through the columns
in the order shown and stop at the ends; `.` repeats the last move. In Visual
mode `>` / `<` / `m` move the whole selection as one undo step; with
`done_status` set, a selection move that would complete or reopen a task is
refused (`x` completes a selection). `fm` filters on the literal tag
(untagged tasks never match, even with `default_status`); `space` in the
picker keeps the current status and adds more, and a task matches any
selected one. The filter sidebar lists a **STATUSES** section with open-task
counts (done.txt's in the archive view); its place in the sidebar follows
`filter_sections`. Typing `status:` in the add/edit dialog suggests columns
in board order. When `complete_parent_with_subtasks` completes a parent, the
parent moves to `done_status` too.

`statuses` also takes the TOML array form, e.g.
`statuses = ["backlog", "todo", "done"]`.

### Recurrence builder

Typing `rec:` in the create/edit dialog — or picking `/rec` from the slash
menu — opens the **↻ REPEAT** builder over the dialog. `j`/`k` (or `Tab`)
move between the interval, unit, and mode fields; `h`/`l` (or `+`/`-`) change
the focused field's value; `Enter` writes the `rec:` token and `Esc` cancels.

To skip the builder and type recurrence values by hand, set:

```toml
recurrence_builder = false
```

`rec:` then stays plain text, and `/rec` inserts a bare `rec:` key for you to
complete. The setting is config-only (no in-app toggle) and hot-reloads like
every other field. Other pickers are unaffected — `due:` and `t:` still open
the calendar.

### Search mode

`/` search, saved searches (and their sidebar counts) and `tuxedo ls` terms
match free text fuzzily by default: the letters must appear in order, with
gaps allowed, so `/week` also finds "**W**rit**e** L**e**dger-CLI Boo**k**ing".
When a task contains the query as one contiguous run, that run is what gets
highlighted. For plain case-insensitive substring matching, set:

```toml
search_mode = "substring"
```

A `due:` term still filters by date range in either mode. The command palette
always matches fuzzily. The setting is config-only (shown in the `,` settings
screen) and hot-reloads like every other field.
### Search parent directories

By default tuxedo only looks for `./todo.txt` in the current directory. To
also search parent directories (nearest first, up to the filesystem root),
pass `--search-up` (`tuxedo --search-up`, `tuxedo --search-up ls`) or set:

```toml
search_parent_dirs = true
```

The found `todo.txt` takes the place of `./todo.txt` in the lookup order: an
explicit `FILE` argument still wins, and it takes precedence over `$TODO_FILE`
and `$TODO_DIR`. Like `./todo.txt`, it archives into its sibling `done.txt`
and ignores `$DONE_FILE`.

### Color depth

Themes use 24-bit colors. Terminals without truecolor support (notably
macOS Terminal.app on many macOS versions) render them wrong, so tuxedo
picks a color depth with `color_mode`:

- `auto` (default): truecolor when `COLORTERM` is `truecolor` or `24bit`,
  256 colors in Terminal.app (`TERM_PROGRAM=Apple_Terminal`), truecolor
  everywhere else.
- `truecolor`: always use the theme's exact colors.
- `256`: map every theme color to the nearest xterm 256-color index.

```toml
color_mode = "256"
```

`color_mode` is read at startup; restart tuxedo after changing it.

### Mouse

In Normal and Visual mode, clicking a task row moves the cursor to it, the
scroll wheel moves the cursor like `j`/`k`, and clicking a project/context in
the sidebar or a `+project`/`@context` in the detail pane adds it to the
filter, or removes it when it's already selected.

While tuxedo captures the mouse, plain clicks no longer open hyperlinks or
start a text selection. Hold Shift (Shift-click / Shift-drag) to get your
terminal's native behaviour back — on macOS Terminal and iTerm2 that's
Option (⌥) instead. To turn mouse capture off entirely:

```toml
mouse = false
```

The setting is config-only and hot-reloads like every other field.

### Last-updated tags

To record when a task was last touched, turn on:

```toml
track_updated = true
```

Every change tuxedo makes to an existing task line — in the TUI or the CLI:
editing, priority, projects/contexts, rescheduling, completing or reopening —
then sets a single `updated:YYYY-MM-DD` tag to today, replacing any older
`updated:` value. Adding a task and moving tasks to or from `done.txt` leave
the tag alone, and the next occurrence of a recurring task starts without one.
`u` restores the line exactly as it was. Off by default; config-only and
hot-reloads.

### Autocomplete from the archive

`+project` / `@context` autocomplete only suggests tags from `todo.txt` by
default. To also offer tags from `done.txt`, set:

```toml
include_in_autocomplete = true
```

or list just the archived tags you still use, comma-separated:

```toml
include_in_autocomplete = "+garden, @errands"
```

The setting is config-only and hot-reloads.

### Status markers

Bracket status markers in task text can be color-coded. It is off by
default; turn it on with:

```toml
status_markers = "fg"   # color the marker characters
# status_markers = "bg" # or color the marker background
```

| Marker | Meaning | Theme key |
| --- | --- | --- |
| `[ ]` `[_]` | open | `marker.open` |
| `[x]` | done | `marker.done` |
| `[-]` | cancelled | `marker.cancelled` |
| `[i]` | info | `marker.info` |
| `[!]` | important | `marker.important` |
| `[.]` `[..]` `[·]` | in progress | `marker.important` |
| `[?]` | question | `marker.question` |

A marker counts only when it stands alone, separated by whitespace or the
line edge (`[x]y` stays plain). Only the marker itself is colored, in the
list and archive views. Recolor markers with the per-element theme keys
above (see [Custom themes](#custom-themes)). The setting is config-only and
hot-reloads.
### Date format

Dates show as ISO `YYYY-MM-DD` by default. Set `date_format` to any
[chrono strftime](https://docs.rs/chrono/latest/chrono/format/strftime/index.html)
pattern to change how they are displayed:

```toml
date_format = "%d.%m.%Y"   # 15.05.2026
date_format = "%a %b %e"   # Fri May 15
```

It applies to `due:` dates in task rows, the detail pane's created / due /
done dates, archive date headers, and the add/edit dialog's due preview.
Display-only: `todo.txt` and the text you type stay ISO. An invalid pattern
(e.g. an unknown `%Q`, or a time field like `%H`) falls back to ISO and is
reported in the status bar and on stderr when tuxedo exits. Hot-reloads.
A `due:` time is shown after the formatted date (`15.05.2026 14:30`).

### Hiding `key:value` tags

Some `key:value` extensions are for machines, not eyes — e.g. a `uid:` you
sync against. Add a comma-separated `hide_keys` line to `config.toml` and
those keys' tokens are dropped from the task rows (list and archive views):

```toml
hide_keys = "uid, sync"
```

Matching is case-insensitive. Hiding is purely visual — the tags stay on
disk untouched, still serialize, and still show in the detail pane's **RAW**
section (a deliberate escape hatch). Searches still match hidden text; the
hidden characters just aren't drawn.

### Links

`Ctrl-O` opens the current task's link with the system opener (`open` on
macOS, `xdg-open` on Linux, the default URL handler on Windows). A link is any of these in the
task:

- a bare `http://` or `https://` URL
- a `link:<url>` tag whose URL starts with `http://`, `https://` or
  `mailto:`, e.g. `link:https://example.com/spec`; other `link:` values (file
  paths, `file:` URLs, …) are refused with a message in the status bar
- a `<key>:<value>` tag whose key has a `link.<key>` template in `config.toml`

When a task has more than one, `Ctrl-O` lists them in the order they appear:
`j` / `k` and `Enter` (or `1`–`9`) open one, `Esc` cancels. Tokens that lead
to the same URL are listed once.

A template is a URL with `{}` where the tag's value goes, percent-encoded
(letters, digits and `-._~` are kept as is). With

```toml
link.github = "https://github.com/webstonehq/tuxedo/issues/{}"
link.jira = "https://example.atlassian.net/browse/{}"
```

`github:123` opens `https://github.com/webstonehq/tuxedo/issues/123` and
`jira:OPS-7` opens the matching Jira ticket. Templates without `{}` are
ignored. `#` prompts for an issue number and appends a `github:<n>` tag;
pressing `Ctrl-O` on a task with a `github:` tag and no other link, before
`link.github` is set, flashes a reminder to add it. If the opener can't be
started or reports an error, the status bar says so and tuxedo keeps running.

Templates can differ per project. A `[dir."<path>"]` table applies to todo
files in that directory or anywhere below it, and its `link.<key>` templates
replace the global ones of the same key:

```toml
[dir."~/code/project_a"]
link.github = "https://github.com/org/project_a/issues/{}"
link.jira = "https://jira.example.com/browse/{}"
```

With this, `github:42` in `~/code/project_a/todo.txt` or
`~/code/project_a/main/todo.txt` opens `project_a`'s issue 42, while todo files
elsewhere keep the global `link.github`. The path is absolute or starts with
`~`; on Windows, quote it as `'C:\code\project_a'` so the backslashes aren't
read as escapes. Tables stack: when several match, each deeper one applies on
top of the shallower ones, so a `[dir."~/code/project_a/main"]` table that
only sets `link.github` keeps `project_a`'s `link.jira`. Like all tables,
these go after the top-level keys.

### Blocked tasks

Tasks blocked by an undone [dependency](#dependencies) are shown dimmed by
default. To hide them from the main list, set:

```toml
show_blocked = false
```

`B` toggles the setting in-app and writes it back to `config.toml`.

### Completing parents with subtasks

By default, completing the last open [subtask](#subtasks) only unblocks its
parent. To complete the parent too, set:

```toml
complete_parent_with_subtasks = true
```

Completing with `x` (or a visual-mode bulk `x`) then also marks done every
parent whose subtasks are now all done, walking up the tree, in the same undo
step. A recurring subtask's next occurrence counts as open, and an
auto-completed parent doesn't spawn a recurring successor. Marking a subtask
undone leaves its parent alone. The CLI `do` command doesn't apply this
setting.

### Relative dates

Show `due:` and `t:` dates as relative labels in the list and detail pane:
`today`, `tomorrow`, `yesterday`, `in 5d`, `3d ago`. Dates more than two
weeks away keep their absolute form. Within that window the label replaces
`date_format`, and a `due:` time follows it (`tomorrow 14:30`). Display only:
the todo file and the edit dialog keep the raw `YYYY-MM-DD` text.

```toml
relative_dates = true
```

`R` toggles the setting in-app and writes it back to `config.toml`.

## Development

```sh
mise run fmt      # cargo fmt --all
mise run clippy   # cargo clippy --all-targets --locked -- -D warnings
mise run test     # cargo test --locked
```

CI runs all three on every push and pull request. Tasks are also runnable as
plain `cargo` commands if you don't use [mise](https://mise.jdx.dev/).

## Acknowledgments

- [todo.txt](http://todotxt.org/) by Gina Trapani — the format that makes a tool like this possible.
- [ratatui](https://ratatui.rs/) and [crossterm](https://github.com/crossterm-rs/crossterm) — the rendering and terminal-input crates tuxedo is built on.

## Roadmap

See [github.com/webstonehq/tuxedo/issues](https://github.com/webstonehq/tuxedo/issues).

## Contributing

Issues and pull requests are welcome. For larger changes, please open an
issue first to discuss the approach. Run `mise run preflight` (or the
plain cargo equivalents described in [Development](#development)) before submitting.

### Use of AI

Go for it, **except** in issue and PR descriptions 🙏. If you don't take the time
to write, I won't take the time to read and close the issue or PR.

## License

Released under the [MIT License](https://opensource.org/licenses/MIT).
