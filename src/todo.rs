use std::path::Path;

/// Why a line couldn't be parsed into a `Task`. Only `Empty` exists today —
/// the parser is permissive enough that almost anything else produces a
/// (possibly weird) `Task`. Kept as an enum so we can add reasons later
/// without changing every call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Empty,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ParseError::Empty => "empty",
        })
    }
}

/// Why a `+project` / `@context` mutation was rejected. `Invalid` covers
/// names that would break tokenization (whitespace, sigils, colons); `Parse`
/// would fire only if a constructed line failed to re-parse, which the
/// validators ensure cannot happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagError {
    Invalid,
    Parse(ParseError),
}

impl std::fmt::Display for TagError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TagError::Invalid => f.write_str("invalid name"),
            TagError::Parse(e) => write!(f, "{}", e),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Task {
    pub raw: String,
    pub clean_raw: String,
    pub done: bool,
    pub done_date: Option<String>,
    pub priority: Option<char>,
    pub created_date: Option<String>,
    pub projects: Vec<String>,
    pub contexts: Vec<String>,
    /// Date part of the `due:` tag (`YYYY-MM-DD`), or its raw value when it
    /// isn't a recognised date/date-time. Date-only consumers (grouping,
    /// range search, thresholds) keep reading this unchanged.
    pub due: Option<String>,
    /// `HH:MM` (24h) when the tag is `due:YYYY-MM-DDTHH:MM`, else `None`.
    pub due_time: Option<String>,
    /// Raw value of the `rec:` tag if present, e.g. `"+1m"` or `"3b"`. Stored
    /// as the unparsed string so a malformed value round-trips intact through
    /// `serialize` — only the spawn-on-complete code path needs to parse it.
    pub rec: Option<String>,
    /// Raw value of the `t:` (threshold) tag if present, e.g. `"2026-08-01"`
    /// or `"-3d"`. Stored unparsed for round-trip integrity; the visibility
    /// filter parses it on demand via `crate::threshold`.
    pub threshold: Option<String>,
    pub notes: Vec<String>,
    /// Value of the first `id:` tag, if present. Dependency target: this task
    /// is blocked while any undone task carries a matching `p:` (topydo
    /// convention). Later `id:` tags are ignored.
    pub id: Option<String>,
    /// Values of every `p:` tag, in order. Each names the `id:` of a task
    /// that waits on this one.
    pub parents: Vec<String>,
    /// Value of the first `status:` tag, if present: the task's board
    /// column. Later duplicates are ignored, like `due:`.
    pub status: Option<String>,
}

pub fn parse_line(raw: &str) -> Result<Task, ParseError> {
    let line = raw.trim();
    if line.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut rest: &str = line;
    let mut done = false;
    let mut done_date: Option<String> = None;

    if let Some(stripped) = strip_prefix_x(rest) {
        done = true;
        rest = stripped;
        if let Some((date, after)) = take_iso_date_prefix(rest) {
            done_date = Some(date);
            rest = after;
        }
    }

    let mut priority: Option<char> = None;
    if let Some((c, after)) = take_priority_prefix(rest) {
        priority = Some(c);
        rest = after;
    }

    let mut created_date: Option<String> = None;
    if let Some((date, after)) = take_iso_date_prefix(rest) {
        created_date = Some(date);
        rest = after;
    }

    let projects = collect_tokens(rest, '+');
    let contexts = collect_tokens(rest, '@');
    let (due, due_time) = match find_kv(rest, "due") {
        Some(v) => {
            let (date, time) = split_due(&v);
            (Some(date.to_string()), time.map(str::to_string))
        }
        None => (None, None),
    };
    let rec = find_kv(rest, "rec");
    let threshold = find_kv(rest, "t");
    let notes = find_quoted_kv(rest, "note");
    let id = find_kv(rest, "id");
    let parents = find_kv_all(rest, "p");
    let status = find_kv(rest, "status");
    let clean_raw = body_after_quoted_kv(line);

    Ok(Task {
        raw: line.to_string(),
        clean_raw,
        done,
        done_date,
        priority,
        created_date,
        projects,
        contexts,
        due,
        due_time,
        rec,
        threshold,
        notes,
        id,
        parents,
        status,
    })
}

/// Split a `due:` value into its date and optional `HH:MM` time. Only a
/// real calendar date followed by `T` and a valid 24h `HH:MM` splits;
/// anything else comes back whole with no time, so malformed values keep
/// round-tripping exactly as before.
pub fn split_due(value: &str) -> (&str, Option<&str>) {
    if value.len() == 16
        && let (Some(date), Some("T"), Some(time)) =
            (value.get(..10), value.get(10..11), value.get(11..))
        && chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
        && time.as_bytes()[2] == b':'
        && chrono::NaiveTime::parse_from_str(time, "%H:%M").is_ok()
    {
        return (date, Some(time));
    }
    (value, None)
}

/// Join a date and optional time back into a `due:` value.
pub fn join_due(date: &str, time: Option<&str>) -> String {
    match time {
        Some(t) => format!("{date}T{t}"),
        None => date.to_string(),
    }
}

fn strip_prefix_x(s: &str) -> Option<&str> {
    let mut chars = s.chars();
    if chars.next()? == 'x' {
        let rest = chars.as_str();
        if rest.starts_with(' ') || rest.starts_with('\t') {
            return Some(rest.trim_start());
        }
    }
    None
}

/// Strip a leading `YYYY-MM-DD` token. Returns `(date_string, rest)` only if
/// the prefix is a *real* calendar date — `9999-99-99` and other invalid
/// month/day combos are rejected so they don't poison sort/grouping code that
/// later trusts the value.
fn take_iso_date_prefix(s: &str) -> Option<(String, &str)> {
    let candidate = s.get(..10)?;
    if chrono::NaiveDate::parse_from_str(candidate, "%Y-%m-%d").is_err() {
        return None;
    }
    if s.len() == 10 {
        return Some((candidate.to_string(), ""));
    }
    let bytes = s.as_bytes();
    if bytes[10] == b' ' || bytes[10] == b'\t' {
        return Some((candidate.to_string(), s[11..].trim_start()));
    }
    None
}

fn take_priority_prefix(s: &str) -> Option<(char, &str)> {
    let bytes = s.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'('
        && bytes[1].is_ascii_uppercase()
        && bytes[2] == b')'
        && (bytes[3] == b' ' || bytes[3] == b'\t')
    {
        return Some((bytes[1] as char, s[4..].trim_start()));
    }
    None
}

fn collect_tokens(s: &str, sigil: char) -> Vec<String> {
    let mut out = Vec::new();
    for tok in s.split_whitespace() {
        if let Some(rest) = tok.strip_prefix(sigil)
            && !rest.is_empty()
        {
            out.push(rest.to_string());
        }
    }
    out
}

/// Find the value of `key:value` for a specific key. Returns the first hit;
/// later duplicates are ignored.
fn find_kv(s: &str, key: &str) -> Option<String> {
    kv_values(s, key).next().map(str::to_string)
}

/// Every value of `key:value` for a specific key, in order of appearance.
fn find_kv_all(s: &str, key: &str) -> Vec<String> {
    kv_values(s, key).map(str::to_string).collect()
}

fn kv_values<'a>(s: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> {
    s.split_whitespace().filter_map(move |tok| {
        let (k, v) = tok.split_once(':')?;
        (is_valid_key(k) && !v.is_empty() && !v.starts_with('"') && k == key).then_some(v)
    })
}

/// Find the value of `key:"value" where value can contain spaces and is enclosed in double quotes.
/// Returns the first hit; later duplicates are ignored.
fn find_quoted_kv(s: &str, key: &str) -> Vec<String> {
    let culprit = format!(r#"{key}:""#);
    let Some(st) = s.find(&culprit) else {
        return vec![];
    };
    if st > 0 {
        let prev_char = s.as_bytes()[st - 1];
        if prev_char != b' ' && prev_char != b'\t' {
            return vec![];
        }
    }
    if !is_valid_key(key) {
        return vec![];
    }
    let v_st = st + culprit.len();
    let rest = &s[v_st..];
    let Some(end) = rest.find('"') else {
        return vec![];
    };
    rest[..end].split(". ").map(str::to_owned).collect()
}

fn is_valid_key(k: &str) -> bool {
    let mut chars = k.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Set the single-valued `key:value` tag on `raw`. Replaces the first
/// `key:` token in place, drops later duplicates, and appends the token when
/// none exists; `None` removes every one. Quoted values (`note:"..."`) are
/// not `key:value` tokens and stay untouched. Whitespace between tokens is
/// normalized to single spaces.
pub fn set_kv(raw: &str, key: &str, value: Option<&str>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut placed = false;
    for tok in raw.split_whitespace() {
        let is_key = tok
            .split_once(':')
            .is_some_and(|(k, v)| k == key && !v.is_empty() && !v.starts_with('"'));
        if !is_key {
            out.push(tok.to_string());
        } else if !placed {
            placed = true;
            if let Some(v) = value {
                out.push(format!("{key}:{v}"));
            }
        }
    }
    if !placed && let Some(v) = value {
        out.push(format!("{key}:{v}"));
    }
    out.join(" ")
}

pub fn parse_file(s: &str) -> Vec<Task> {
    s.lines().filter_map(|line| parse_line(line).ok()).collect()
}

pub fn serialize(tasks: &[Task]) -> String {
    let mut out = String::new();
    for t in tasks {
        out.push_str(&t.raw);
        out.push('\n');
    }
    out
}

/// Atomically write `body` to `path` (write to .tmp sibling, rename).
/// If `path` is a symlink, resolves it to its real target first, so the
/// write stays atomic while preserving the link. The replaced file's
/// permissions carry over to the new one, and the data is flushed to disk
/// before the rename so a crash can't leave an empty or partial file
/// behind.
pub fn write_atomic(path: &Path, body: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let target = if path.is_symlink() {
        match std::fs::canonicalize(path) {
            Ok(target) => target,
            // Dangling link: the target doesn't exist yet, so there's nothing
            // to replace atomically. Write through the link to create it.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return std::fs::write(path, body);
            }
            Err(e) => return Err(e),
        }
    } else {
        path.to_path_buf()
    };
    let tmp = target.with_extension("tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(body.as_bytes())?;
    match std::fs::metadata(&target) {
        Ok(meta) => file.set_permissions(meta.permissions())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, &target)?;
    sync_parent_dir(&target);
    Ok(())
}

/// Best-effort fsync of `path`'s directory so a completed rename survives a
/// crash. Windows can't open a directory as a file; there it's a no-op.
fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    {
        let dir = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        if let Ok(dir) = std::fs::File::open(dir) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

impl Task {
    /// Human-readable due value: `2026-07-01 14:30` for a timed due, the
    /// bare date otherwise.
    pub fn due_display(&self) -> Option<String> {
        let due = self.due.as_deref()?;
        Some(match self.due_time.as_deref() {
            Some(t) => format!("{due} {t}"),
            None => due.to_string(),
        })
    }

    /// Mark this task complete as of `today`. No-op if already done.
    /// The serialized line follows todo.txt convention: `x DONE CREATED BODY`,
    /// where `BODY` has had any leading priority/created-date stripped. A
    /// priority is kept as a trailing `pri:X` tag (the spec forbids `(X)` on a
    /// done line) so `unmark_done` can restore it. If the task carried no
    /// creation date, `today` is used so the line stays well-formed.
    pub fn mark_done(&mut self, today: &str) -> Result<(), ParseError> {
        if self.done {
            return Ok(());
        }
        let created = self
            .created_date
            .clone()
            .unwrap_or_else(|| today.to_string());
        let body = body_after_priority(&self.raw);
        let new_raw = match self.priority {
            Some(p) => format!("x {today} {created} {body} pri:{p}"),
            None => format!("x {today} {created} {body}"),
        };
        self.replace_from_raw(&new_raw)
    }

    /// Reverse `mark_done`: drop the leading `x ` and the done-date token, and
    /// turn a `pri:X` tag back into a leading `(X)` priority.
    pub fn unmark_done(&mut self) -> Result<(), ParseError> {
        if !self.done {
            return Ok(());
        }
        let after_x = self.raw.strip_prefix("x ").unwrap_or(&self.raw);
        let body = if self.done_date.is_some() {
            // mark_done emits "x DONE_DATE CREATED BODY". Drop the 10-char
            // date plus its trailing space.
            let bytes = after_x.as_bytes();
            if bytes.len() >= 11 && (bytes[10] == b' ' || bytes[10] == b'\t') {
                after_x[11..].trim_start().to_string()
            } else {
                after_x.to_string()
            }
        } else {
            after_x.to_string()
        };
        let is_pri = |tok: &str| {
            tok.strip_prefix("pri:")
                .is_some_and(|v| v.len() == 1 && v.as_bytes()[0].is_ascii_uppercase())
        };
        let Some(pri) = body.split_whitespace().rfind(|t| is_pri(t)) else {
            return self.replace_from_raw(&body);
        };
        let rest: Vec<&str> = body.split_whitespace().filter(|t| !is_pri(t)).collect();
        let new_raw = format!("({}) {}", &pri[4..], rest.join(" "));
        self.replace_from_raw(&new_raw)
    }

    /// Set or clear this task's priority. The priority byte is replaced in
    /// place at the start of the line; nothing else changes.
    pub fn set_priority(&mut self, priority: Option<char>) -> Result<(), ParseError> {
        let body = strip_priority(&self.raw);
        let new_raw = match priority {
            Some(p) => format!("({p}) {body}"),
            None => body.to_string(),
        };
        self.replace_from_raw(&new_raw)
    }

    /// Append `+name` to the line. Returns `Ok(true)` if added, `Ok(false)`
    /// if the project was already present.
    pub fn add_project(&mut self, name: &str) -> Result<bool, TagError> {
        self.add_tag(name, '+', |t| &t.projects)
    }

    /// Append `@name` to the line. Returns `Ok(true)` if added, `Ok(false)`
    /// if the context was already present.
    pub fn add_context(&mut self, name: &str) -> Result<bool, TagError> {
        self.add_tag(name, '@', |t| &t.contexts)
    }

    /// Remove every `@name` token from the line. Returns `Ok(true)` if any
    /// was removed, `Ok(false)` if the context was absent.
    pub fn remove_context(&mut self, name: &str) -> Result<bool, TagError> {
        if !is_valid_tag_name(name) {
            return Err(TagError::Invalid);
        }
        if !self.contexts.iter().any(|c| c == name) {
            return Ok(false);
        }
        let needle = format!("@{name}");
        let new_raw = self
            .raw
            .split_whitespace()
            .filter(|tok| *tok != needle)
            .collect::<Vec<_>>()
            .join(" ");
        self.replace_from_raw(&new_raw).map_err(TagError::Parse)?;
        Ok(true)
    }

    /// Remove every `+name` token from the line. Returns `Ok(true)` if any
    /// was removed, `Ok(false)` if the project was absent.
    pub fn remove_project(&mut self, name: &str) -> Result<bool, TagError> {
        if !is_valid_tag_name(name) {
            return Err(TagError::Invalid);
        }
        if !self.projects.iter().any(|p| p == name) {
            return Ok(false);
        }
        let needle = format!("+{name}");
        let new_raw = self
            .raw
            .split_whitespace()
            .filter(|tok| *tok != needle)
            .collect::<Vec<_>>()
            .join(" ");
        self.replace_from_raw(&new_raw).map_err(TagError::Parse)?;
        Ok(true)
    }

    /// Rename every `@name` token from the line. Returns `Ok(true)` if every
    /// @name was renamed, `Ok(false)` if the context was absent.
    pub fn rename_context(&mut self, name: &str, new_name: &str) -> Result<bool, TagError> {
        if !self.remove_context(name)? {
            return Ok(false);
        };
        self.add_context(new_name)?;
        Ok(true)
    }

    /// Rename every `+name` token from the line. Returns `Ok(true)` if every
    /// +name was renamed, `Ok(false)` if the project was absent.
    pub fn rename_project(&mut self, name: &str, new_name: &str) -> Result<bool, TagError> {
        if !self.remove_project(name)? {
            return Ok(false);
        };
        self.add_project(new_name)?;
        Ok(true)
    }

    fn add_tag(
        &mut self,
        name: &str,
        sigil: char,
        existing: impl Fn(&Task) -> &Vec<String>,
    ) -> Result<bool, TagError> {
        if !is_valid_tag_name(name) {
            return Err(TagError::Invalid);
        }
        if existing(self).iter().any(|x| x == name) {
            return Ok(false);
        }
        let new_raw = format!("{} {sigil}{name}", self.raw.trim_end());
        self.replace_from_raw(&new_raw).map_err(TagError::Parse)?;
        Ok(true)
    }

    /// Re-parse `raw` and overwrite self. Only mutates on success, so a
    /// failed parse leaves the task untouched.
    fn replace_from_raw(&mut self, raw: &str) -> Result<(), ParseError> {
        *self = parse_line(raw)?;
        Ok(())
    }
}

/// Next priority in the `presets` ring: each preset in order, then clear,
/// then wrap. A priority outside the ring is cleared.
pub fn next_in_cycle(current: Option<char>, presets: &[char]) -> Option<char> {
    let Some(c) = current else {
        return presets.first().copied();
    };
    match presets.iter().position(|&p| p == c) {
        Some(i) if i + 1 < presets.len() => Some(presets[i + 1]),
        _ => None,
    }
}

/// True if `s` begins with a `(X) ` priority token.
pub fn starts_with_priority(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 4 && b[0] == b'(' && b[1].is_ascii_uppercase() && b[2] == b')' && b[3] == b' '
}

/// True if `s` begins with a `YYYY-MM-DD` token (followed by EOL or whitespace
/// is not required here — callers use this as a hint, not a tokenizer).
pub fn starts_with_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 10
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4] == b'-'
        && b[5].is_ascii_digit()
        && b[6].is_ascii_digit()
        && b[7] == b'-'
        && b[8].is_ascii_digit()
        && b[9].is_ascii_digit()
}

/// Strip a leading `(X) ` priority token if present, otherwise return the
/// input unchanged.
pub fn strip_priority(raw: &str) -> &str {
    let b = raw.as_bytes();
    if b.len() >= 4 && b[0] == b'(' && b[1].is_ascii_uppercase() && b[2] == b')' && b[3] == b' ' {
        return &raw[4..];
    }
    raw
}

/// A project/context name is valid if non-empty and contains no characters
/// that would break the todo.txt tokenization: whitespace splits a tag in
/// half, and `+`/`@`/`:` collide with the format's own sigils.
pub fn is_valid_tag_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| !c.is_whitespace() && c != '+' && c != '@' && c != ':')
}

pub fn body_after_priority(raw: &str) -> &str {
    let mut s = raw;
    if let Some(stripped) = strip_prefix_x(s) {
        s = stripped;
        if let Some((_, after)) = take_iso_date_prefix(s) {
            s = after;
        }
    }
    if let Some((_, after)) = take_priority_prefix(s) {
        s = after;
    }
    if let Some((_, after)) = take_iso_date_prefix(s) {
        s = after;
    }
    s
}

pub fn body_after_quoted_kv(raw: &str) -> String {
    let mut body = raw.to_string();
    while let Some(st) = body.find(r#":""#) {
        let before = &body[..st];
        let after = &body[st + 2..];
        let st_key = before
            .rfind(char::is_whitespace)
            .map(|i| i + 1)
            .unwrap_or(0);
        if let Some(second_aps) = after.find('"') {
            let after = after[second_aps + 1..].trim_start();
            body = format!("{}{}", &before[..st_key], after);
        } else {
            break;
        }
    }
    body.trim().to_string()
}

/// Description text only: strip the leading `x `, done/created dates, and
/// priority via `body_after_priority`, then drop every `+project`,
/// `@context`, and `key:value` token from what remains. Whitespace between
/// surviving words collapses to single spaces. Returns an owned `String`
/// because we're filtering tokens, not slicing a prefix.
pub fn body_only(raw: &str) -> String {
    let new_body = body_after_quoted_kv(raw);
    body_after_priority(&new_body)
        .split_whitespace()
        .filter(|tok| !is_meta_token(tok))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn is_meta_token(tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix('+')
        && !rest.is_empty()
    {
        return true;
    }
    if let Some(rest) = tok.strip_prefix('@')
        && !rest.is_empty()
    {
        return true;
    }
    if let Some((k, v)) = tok.split_once(':')
        && is_valid_key(k)
        && !v.is_empty()
    {
        return true;
    }
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn status_is_the_first_status_tag() {
        let t = super::parse_line("fix it status:in_review status:done").unwrap();
        assert_eq!(t.status.as_deref(), Some("in_review"));
        let t = super::parse_line("no column").unwrap();
        assert_eq!(t.status, None);
    }

    #[test]
    fn set_kv_replaces_in_place_and_drops_duplicates() {
        assert_eq!(
            super::set_kv("a status:todo b status:done", "status", Some("doing")),
            "a status:doing b"
        );
    }

    #[test]
    fn set_kv_appends_when_absent() {
        assert_eq!(
            super::set_kv("(A) task +x", "status", Some("todo")),
            "(A) task +x status:todo"
        );
    }

    #[test]
    fn set_kv_none_removes_every_token() {
        assert_eq!(
            super::set_kv("a status:todo b status:done", "status", None),
            "a b"
        );
    }

    #[test]
    fn set_kv_leaves_quoted_values_and_other_keys_alone() {
        assert_eq!(
            super::set_kv(r#"a note:"x" mystatus:1"#, "note", Some("y")),
            r#"a note:"x" mystatus:1 note:y"#
        );
    }

    use super::*;

    #[cfg(unix)]
    fn symlink_scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tuxedo-symlink-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_preserves_symlink_and_updates_target() {
        let dir = symlink_scratch("live");
        let target = dir.join("real.txt");
        let link = dir.join("todo.txt");
        std::fs::write(&target, "old\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        write_atomic(&link, "new\n").unwrap();

        assert!(link.is_symlink(), "link must survive the write");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new\n");
        assert!(
            !dir.join("real.tmp").exists(),
            "tmp file must be renamed away"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_through_dangling_symlink_creates_target() {
        let dir = symlink_scratch("dangling");
        let target = dir.join("real.txt");
        let link = dir.join("done.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        write_atomic(&link, "x done\n").unwrap();

        assert!(link.is_symlink(), "link must survive the write");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "x done\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_keeps_the_replaced_files_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = symlink_scratch("mode");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // 0o700: a mode a freshly created file never gets (no x bits).
        let plain = dir.join("todo.txt");
        std::fs::write(&plain, "old\n").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o700)).unwrap();
        write_atomic(&plain, "new\n").unwrap();
        assert_eq!(std::fs::read_to_string(&plain).unwrap(), "new\n");
        assert_eq!(mode(&plain), 0o700);

        // Through a symlink the link target's mode is the one kept.
        let target = dir.join("real.txt");
        let link = dir.join("done.txt");
        std::fs::write(&target, "old\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&target, &link).unwrap();
        write_atomic(&link, "new\n").unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new\n");
        assert_eq!(mode(&target), 0o700);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parse_line_empty_returns_err() {
        assert!(matches!(parse_line(""), Err(ParseError::Empty)));
        assert!(matches!(parse_line("   "), Err(ParseError::Empty)));
        assert!(matches!(parse_line("\n"), Err(ParseError::Empty)));
    }

    #[test]
    fn parse_line_simple_input_returns_ok() {
        assert!(parse_line("Hello").is_ok());
    }

    #[test]
    fn parse_error_displays_human_message() {
        assert_eq!(format!("{}", ParseError::Empty), "empty");
    }

    #[test]
    fn parses_line_starting_with_non_ascii_after_single_byte() {
        // Regression: `take_iso_date_prefix` used byte indexing (`&s[..10]`)
        // after a byte-length check, which panicked when byte 10 fell inside
        // a multi-byte UTF-8 character. Triggered by tasks like the one
        // below, where '2' is 1 byte and the following Cyrillic chars are
        // 2 bytes each, putting byte 10 inside 'с'.
        let t = parse_line("2Написать задачи на день due:2026-05-11 rec:+1d").unwrap();
        assert_eq!(t.created_date, None);
        assert_eq!(t.due.as_deref(), Some("2026-05-11"));
        assert_eq!(t.rec.as_deref(), Some("+1d"));
    }

    #[test]
    fn rejects_invalid_calendar_dates() {
        // `9999-99-99` is well-formed lexically but not a real date —
        // earlier versions accepted it and let the bogus value flow into
        // sort/grouping code as a string. The parser now refuses.
        let t = parse_line("9999-99-99 not a date").unwrap();
        assert_eq!(t.created_date, None);
        assert!(t.raw.starts_with("9999-99-99"));
    }

    #[test]
    fn parses_priority_and_dates() {
        let t = parse_line("(A) 2026-04-28 Call dentist @phone +health due:2026-05-08").unwrap();
        assert_eq!(t.priority, Some('A'));
        assert_eq!(t.created_date.as_deref(), Some("2026-04-28"));
        assert_eq!(t.due.as_deref(), Some("2026-05-08"));
        assert_eq!(t.projects, vec!["health"]);
        assert_eq!(t.contexts, vec!["phone"]);
        assert!(!t.done);
        assert_eq!(t.rec, None);
    }

    #[test]
    fn parses_due_with_time() {
        let t = parse_line("Standup due:2026-07-01T14:30 +work").unwrap();
        assert_eq!(t.due.as_deref(), Some("2026-07-01"));
        assert_eq!(t.due_time.as_deref(), Some("14:30"));
        assert_eq!(t.due_display().as_deref(), Some("2026-07-01 14:30"));
        assert_eq!(serialize(&[t]), "Standup due:2026-07-01T14:30 +work\n");

        let t = parse_line("Standup due:2026-07-01").unwrap();
        assert_eq!(t.due_time, None);
        assert_eq!(t.due_display().as_deref(), Some("2026-07-01"));
    }

    #[test]
    fn malformed_due_time_keeps_raw_value() {
        for v in [
            "2026-07-01T25:00",
            "2026-07-01T9:30",
            "2026-07-01T09:30:00",
            "2026-13-01T09:30",
            "2026-07-01T09-30",
        ] {
            let t = parse_line(&format!("a due:{v}")).unwrap();
            assert_eq!(t.due.as_deref(), Some(v));
            assert_eq!(t.due_time, None, "{v}");
        }
    }

    #[test]
    fn parses_rec_tag() {
        let t = parse_line("2026-05-09 Pay rent due:2026-05-15 rec:+1m").unwrap();
        assert_eq!(t.rec.as_deref(), Some("+1m"));
        assert_eq!(t.due.as_deref(), Some("2026-05-15"));
    }

    #[test]
    fn parses_absolute_threshold_tag() {
        let t = parse_line("2026-04-01 Renew passport t:2026-08-01 +personal").unwrap();
        assert_eq!(t.threshold.as_deref(), Some("2026-08-01"));
    }

    #[test]
    fn parses_relative_threshold_tag() {
        let t = parse_line("Pay rent due:2026-06-01 t:-3d +finance").unwrap();
        assert_eq!(t.threshold.as_deref(), Some("-3d"));
        assert_eq!(t.due.as_deref(), Some("2026-06-01"));
    }

    #[test]
    fn body_only_strips_threshold_token() {
        // The "no chip" rendering choice relies on body_only filtering `t:`
        // out via is_meta_token. Asserting it here so a future change to
        // is_valid_key can't regress this without an explicit test failure.
        assert_eq!(
            body_only("2026-04-01 Renew passport t:2026-08-01 +personal"),
            "Renew passport",
        );
        assert_eq!(
            body_only("Pay rent due:2026-06-01 t:-3d +finance"),
            "Pay rent",
        );
    }

    #[test]
    fn parses_completed() {
        let t = parse_line("x 2026-05-05 2026-05-01 Submit expense report +work @laptop").unwrap();
        assert!(t.done);
        assert_eq!(t.done_date.as_deref(), Some("2026-05-05"));
        assert_eq!(t.created_date.as_deref(), Some("2026-05-01"));
        assert_eq!(t.projects, vec!["work"]);
    }

    #[test]
    fn parses_all_sample_lines() {
        let parsed = parse_file(crate::sample::TODO_RAW);
        assert_eq!(parsed.len(), 19);
        let done = parsed.iter().filter(|t| t.done).count();
        assert_eq!(done, 3);
        let with_due = parsed.iter().filter(|t| t.due.is_some()).count();
        assert_eq!(with_due, 7);
        let with_rec = parsed.iter().filter(|t| t.rec.is_some()).count();
        assert_eq!(with_rec, 1);
        let with_threshold = parsed.iter().filter(|t| t.threshold.is_some()).count();
        assert_eq!(with_threshold, 1);
    }

    #[test]
    fn body_strips_metadata() {
        let raw = "(A) 2026-05-01 Hello world";
        assert_eq!(body_after_priority(raw), "Hello world");
        let raw2 = "x 2026-05-05 2026-05-01 Hello world";
        assert_eq!(body_after_priority(raw2), "Hello world");
    }

    #[test]
    fn body_only_drops_tags_and_kv_pairs() {
        // Plain description survives unchanged.
        assert_eq!(body_only("Hello world"), "Hello world");
        // Priority + creation date prefix are stripped, +project / @context /
        // due:... are filtered out, words collapse to single spaces.
        assert_eq!(
            body_only("(A) 2026-04-28 Call dentist @phone +health due:2026-05-08"),
            "Call dentist",
        );
        // Completed lines lose `x` + done date + creation date as well.
        assert_eq!(
            body_only("x 2026-05-05 2026-05-01 Submit expense report +work @laptop"),
            "Submit expense report",
        );
        // Sigils inside a word (not at the start of a token) are not tags
        // and must be preserved.
        assert_eq!(body_only("email a+b@example.com"), "email a+b@example.com");
        // Lone sigils with no name are not valid tags either.
        assert_eq!(body_only("type @ then context"), "type @ then context");
        // Unknown key:value tokens still drop — todo.txt treats any
        // alphanumeric `key:value` as an extension, so we mirror that.
        assert_eq!(body_only("backup id:abc-123 nightly"), "backup nightly");
    }

    #[test]
    fn round_trip_preserves_raw() {
        let parsed = parse_file(crate::sample::TODO_RAW);
        let serialized = serialize(&parsed);
        let reparsed = parse_file(&serialized);
        assert_eq!(parsed.len(), reparsed.len());
        for (a, b) in parsed.iter().zip(reparsed.iter()) {
            assert_eq!(a.raw, b.raw);
        }
    }

    #[test]
    fn parses_id_and_every_p_value() {
        let t = parse_line("Pour foundation id:1 p:2 p:wall").unwrap();
        assert_eq!(t.id.as_deref(), Some("1"));
        assert_eq!(t.parents, vec!["2".to_string(), "wall".to_string()]);
    }

    #[test]
    fn next_in_cycle_walks_the_default_ring() {
        let ring = ['A', 'B', 'C'];
        assert_eq!(next_in_cycle(None, &ring), Some('A'));
        assert_eq!(next_in_cycle(Some('A'), &ring), Some('B'));
        assert_eq!(next_in_cycle(Some('B'), &ring), Some('C'));
        assert_eq!(next_in_cycle(Some('C'), &ring), None);
    }

    #[test]
    fn next_in_cycle_walks_a_custom_ring_in_order() {
        let ring = ['A', 'C', 'E'];
        assert_eq!(next_in_cycle(None, &ring), Some('A'));
        assert_eq!(next_in_cycle(Some('A'), &ring), Some('C'));
        assert_eq!(next_in_cycle(Some('C'), &ring), Some('E'));
        assert_eq!(next_in_cycle(Some('E'), &ring), None);
    }

    #[test]
    fn next_in_cycle_single_element_ring_toggles() {
        let ring = ['A'];
        assert_eq!(next_in_cycle(None, &ring), Some('A'));
        assert_eq!(next_in_cycle(Some('A'), &ring), None);
    }

    #[test]
    fn next_in_cycle_off_ring_priority_clears() {
        let ring = ['A', 'B', 'C'];
        assert_eq!(next_in_cycle(Some('Z'), &ring), None);
        assert_eq!(next_in_cycle(Some('B'), &['A', 'C']), None);
    }

    #[test]
    fn next_in_cycle_empty_ring_clears() {
        assert_eq!(next_in_cycle(Some('A'), &[]), None);
        assert_eq!(next_in_cycle(None, &[]), None);
    }
}
