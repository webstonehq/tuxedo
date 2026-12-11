---
name: tuxedo-cli
description: Manage todo.txt tasks with the Tuxedo (`tuxedo`) command-line interface — list, add, edit, prioritize, complete, delete and archive tasks safely. Use only when the user explicitly mentions Tuxedo, asks to manage tasks using Tuxedo, or Tuxedo is already established as their task backend; do not use for generic todo or planning requests.
---

# Tuxedo CLI

Tuxedo is a todo.txt manager. `tuxedo <command> [args]` runs a one-shot,
non-interactive command; `tuxedo` with no command opens an interactive TUI,
which an agent must never launch.

This skill describes a process, not the command catalog. The installed
binary's help is the source of truth for commands, aliases and flags.

## Process

Follow these steps for every request.

### 1. Discover the installed version and CLI surface

```sh
tuxedo --version
tuxedo --help
```

Use only commands and flags listed in that help output. If the user asks
for something it does not advertise, say so and suggest upgrading Tuxedo
(`tuxedo update` prints upgrade instructions) instead of improvising with
other tools or editing the file by hand.

### 2. Establish the target todo file

Tuxedo resolves the file in this order: `./todo.txt` if it exists in the
working directory (with `--search-up` or `search_parent_dirs = true` in the
config, the nearest `todo.txt` in it or an ancestor), then `$TODO_FILE`, then
`$TODO_DIR/todo.txt`. That local `todo.txt` archives into its sibling
`done.txt`; otherwise `$DONE_FILE` (default: `done.txt` next to the todo
file) holds archived tasks.

- An existing `./todo.txt` wins over the environment. Act on it only when
  the working directory clearly establishes intent (the user pointed you
  there or is working in that project).
- Otherwise prefer an existing `TODO_FILE` or `TODO_DIR` in the
  environment. To target a file explicitly, run from a directory without a
  `todo.txt` and prefix the command: `TODO_FILE=/path/todo.txt tuxedo ...`.
- If none of these applies, or the target is unclear, ask the user which
  file to use.
- With no `TODO_FILE`, `TODO_DIR` or `./todo.txt`, mutating commands
  refuse (`no todo.txt found`, exit 1), while read-only commands (`list`,
  `listall`, ...) and add-ons silently use a throwaway sample in the system
  temp directory (`tuxedo-sample.txt`). Its tasks are not the user's; never
  report them as such.

### 3. Inspect with JSON

Read tasks with `--json`; do not parse the human-readable text.

```sh
tuxedo list --json            # open tasks: array of task objects
tuxedo list --json +project   # filter by +project, @context or text
tuxedo listall --json         # todo file and done file
```

Each task object has `n` (the task number), `raw` (the full todo.txt line),
`done`, `priority`, `created`, `completed`, `projects`, `contexts`, `due`,
`due_time` (the `HH:MM` of a timed `due:`), `rec` and `t`.

Text output is colored only on a terminal; `-p`/`--plain` forces plain
text and `-c`/`--color` forces color (the last one wins). JSON output is
never colored.

### 4. Resolve task numbers immediately before mutating

Task numbers are 1-based line numbers in the file. They change whenever a
line is deleted or completed tasks are archived, and the file may be edited
by the user or other tools at any time. Never reuse a number from an earlier
read: list again right before each mutation and match on the task's content.

- Exactly one plausible match: act on it.
- Several plausible matches: show them (number and text) and ask the user
  to choose.
- No match: report that nothing matched. Do not guess or pick the closest.

### 5. Mutate within the safety boundaries

Pass `--json` on mutating commands; they print a result object such as
`{"ok":true,"action":"done","tasks":[...]}` (the tasks listed are the ones
that did change). **The exit code is authoritative, not `"ok"`:** 0 means
everything succeeded; treat any non-zero exit as failure even if stdout
holds `"ok":true`. In particular:

- `depri` prints one `{"ok":true,"action":"depri","task":{...}}` line per
  task it changed (a single `task`, not a `tasks` array), and exits 1 if
  any requested task failed.
- A failing post-commit hook exits 1 after the `"ok":true` result was
  already printed: the change was saved, but report the hook failure.
- Usage errors (exit 2), including `unknown option: ...`, are plain text on
  stderr, never JSON, even with `--json`.

Never use commands that open an
editor or prompt for input (e.g. `edit`); use `replace`, `append` or
`prepend` to change task text instead.

Priority belongs to open tasks. Completing a task moves its `(A)` into a
trailing `pri:A` tag in `raw`; `pri`/`depri` on a completed task fails with
`task N is done; reactivate it first`. Report that to the user rather than
editing the tag.

### 6. Verify every mutation

After every change, additions included, read the state again with
`tuxedo list --json` (or `listall --json` after archiving) and confirm the
result: the added task exists with the expected text, the edited or
completed task shows the change, a deleted task is gone. Report what
changed, using the fresh task numbers.

## Safety rules

- **Ordinary changes** — clearly requested additions, edits, completions and
  priority changes — may proceed without extra confirmation.
- **Bulk operations and archiving** (`archive`, or any command acting on
  several tasks) require explicit user approval first.
- **Single deletion** may proceed without another confirmation only when the
  user explicitly asked to delete one unambiguously identified task. Inspect
  immediately before deleting, run `tuxedo del -f --json N` (without `-f`,
  `del` waits for a y/n prompt even with `--json`), then verify the task is
  absent.
- **Broad, inferred or multi-task deletion** requires confirmation of the
  exact tasks first.
- **Preserve the user's meaning when adding.** Pass the user's words to
  `tuxedo add`, after `--` so words that look like flags (`-p`, `-5C`) stay
  in the text: `tuxedo add --json -- buy milk tomorrow`. Tuxedo
  canonicalizes supported natural-language dates and
  recurrence (e.g. `tomorrow` becomes `due:YYYY-MM-DD`, `every month` becomes
  `rec:+1m`). Do not invent priorities, `+projects`, `@contexts`, due dates
  or recurrence rules the user did not ask for. Check the stored `raw` text
  in the result and tell the user how Tuxedo interpreted it.
- **Errors.** A failed command exits non-zero and prints `tuxedo: <message>`
  to stderr (for example `tuxedo: no task 9`); with `--json`, command
  failures (exit 1) instead put
  `{"ok":false,"action":...,"error":"<message>"}` on stderr. Usage errors
  (exit 2) stay plain text. If the message says the file
  changed on disk, retry once: re-read, resolve the task again, and retry
  only if it is still unambiguous. Surface every other error to the user as
  is; do not work around it or retry repeatedly.
- **Never edit todo.txt or done.txt directly** while using this skill; go
  through the CLI so Tuxedo's conflict checks and hooks apply.
