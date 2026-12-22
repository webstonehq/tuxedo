//! Natural-language parser for the add-todo draft.
//!
//! When the user types prose into the add buffer ("Pay rent monthly on the
//! first, show 3 days before due, project home"), this module extracts the
//! structured todo.txt metadata so the caller can rewrite the buffer into
//! canonical form for the user to review.
//!
//! Pure logic — no I/O, no app state. The crate-level wiring lives in
//! `app::mutations::add_from_draft`.
//!
//! Detection (`looks_like_natural_language`) is intentionally conservative:
//! it returns `false` whenever the buffer already contains a `due:` / `rec:`
//! / `t:` token, which gives the rewrite pipeline trivial idempotency — a
//! second Enter on the canonical output falls through to the existing save
//! path.

use chrono::{Datelike, Days, Months, NaiveDate, NaiveTime, Weekday};

use crate::todo;

/// Structured fields extracted from a prose draft. Each `Option` field is
/// `None` when the user didn't say anything about that aspect; `Vec` fields
/// are empty for the same reason. `body` is the input with all recognized
/// phrases stripped and whitespace collapsed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedNl {
    pub body: String,
    pub due: Option<NaiveDate>,
    /// Time of day from `at 3pm` / `at 15:30` / `9am`. A time with no date
    /// phrase lands on `today`.
    pub due_time: Option<NaiveTime>,
    pub rec: Option<String>,
    pub threshold: Option<String>,
    pub projects: Vec<String>,
    pub contexts: Vec<String>,
    pub priority: Option<char>,
    /// A todo.txt creation date that led the draft (`2026-05-01 Buy milk`,
    /// `(A) 2026-05-01 Call mom`). Kept as the line's creation date, never
    /// read as the due date.
    pub created: Option<NaiveDate>,
}

/// Cheap heuristic gating the full parse. Returns `true` when the buffer
/// looks like prose worth interpreting. Three rules:
///
/// 1. A done line (`x 2026-12-01 …`) is never prose: its dates are the
///    completion and creation dates and must not move.
/// 2. The buffer must not already contain a `due:` / `rec:` / `t:` token —
///    that means the user (or a previous NL rewrite) already produced
///    canonical form, so leave it alone.
/// 3. The buffer must contain at least one trigger word (date words,
///    weekdays, months, recurrence vocabulary, `before`, `project`,
///    `context`, …), or start with a date after `today`, which is the due
///    date. A leading date up to `today` is a creation date: a line that
///    only has that goes straight through.
pub fn looks_like_natural_language(text: &str, today: NaiveDate) -> bool {
    if is_done_line(text)
        || has_kv_token(text, "due")
        || has_kv_token(text, "rec")
        || has_kv_token(text, "t")
    {
        return false;
    }
    contains_trigger(text) || leading_date(text).is_some_and(|(_, d)| d > today)
}

/// Main entry point. `today` resolves relative dates ("tomorrow", "the first
/// of the month"). Returns `None` when the parser couldn't extract anything
/// structured — the caller then falls through to the plain save path.
pub fn try_parse(text: &str, today: NaiveDate) -> Option<ParsedNl> {
    try_parse_with_priorities(text, today, &['A', 'B', 'C'])
}

/// Like [`try_parse`], but `priority <letter>` accepts the configured
/// priority letters (the same ring the `p` key cycles), case-insensitively.
pub fn try_parse_with_priorities(
    text: &str,
    today: NaiveDate,
    priorities: &[char],
) -> Option<ParsedNl> {
    let mut scratch = Scratch::new(text);
    let mut parsed = ParsedNl::default();

    pass_leading_prefix(&mut scratch, &mut parsed, today);
    pass_sigiled(&mut scratch, &mut parsed);
    pass_threshold(&mut scratch, &mut parsed);
    let weekday_hint = pass_recurrence(&mut scratch, &mut parsed);
    pass_time(&mut scratch, &mut parsed);
    pass_date(&mut scratch, &mut parsed, today, weekday_hint);
    if parsed.due_time.is_some() && parsed.due.is_none() {
        parsed.due = Some(today);
    }
    pass_project_context(&mut scratch, &mut parsed);
    pass_priority(&mut scratch, &mut parsed, priorities);

    parsed.body = scratch.remaining_cleaned();

    let extracted = parsed.due.is_some()
        || parsed.rec.is_some()
        || parsed.threshold.is_some()
        || !parsed.projects.is_empty()
        || !parsed.contexts.is_empty()
        || parsed.priority.is_some();
    if extracted { Some(parsed) } else { None }
}

/// Serialize a parsed result back to a canonical todo.txt line. Token order
/// is fixed: `(P) body +proj… @ctx… due:… rec:… t:…`. An empty body falls
/// back to `"todo"` so the result is always a well-formed task — the caller
/// is expected to flash a hint so the user knows to fix the body.
pub fn format_as_todo_txt(p: &ParsedNl) -> String {
    let mut out = String::new();
    if let Some(prio) = p.priority {
        out.push('(');
        out.push(prio);
        out.push(')');
        out.push(' ');
    }
    if let Some(created) = p.created {
        out.push_str(&created.format("%Y-%m-%d").to_string());
        out.push(' ');
    }
    let body = p.body.trim();
    if body.is_empty() {
        out.push_str("todo");
    } else {
        out.push_str(body);
    }
    for proj in &p.projects {
        out.push_str(" +");
        out.push_str(proj);
    }
    for ctx in &p.contexts {
        out.push_str(" @");
        out.push_str(ctx);
    }
    if let Some(d) = p.due {
        out.push_str(" due:");
        out.push_str(&d.format("%Y-%m-%d").to_string());
        if let Some(t) = p.due_time {
            out.push('T');
            out.push_str(&t.format("%H:%M").to_string());
        }
    }
    if let Some(r) = &p.rec {
        out.push_str(" rec:");
        out.push_str(r);
    }
    if let Some(t) = &p.threshold {
        out.push_str(" t:");
        out.push_str(t);
    }
    out
}

// ---------------------------------------------------------------------------
// Trigger detection
// ---------------------------------------------------------------------------

/// A todo.txt done line: `x` and a space or tab at the start.
fn is_done_line(text: &str) -> bool {
    text.trim_start()
        .strip_prefix('x')
        .is_some_and(|rest| rest.starts_with([' ', '\t']))
}

fn has_kv_token(text: &str, key: &str) -> bool {
    for tok in text.split_whitespace() {
        if let Some((k, v)) = tok.split_once(':')
            && k == key
            && !v.is_empty()
        {
            return true;
        }
    }
    false
}

fn contains_trigger(text: &str) -> bool {
    let lower = ascii_lower(text);
    let words: Vec<&str> = lower
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '!' | '?')))
        .collect();

    const SINGLE_TRIGGERS: &[&str] = &[
        // date words
        "today",
        "tonight",
        "tomorrow",
        "yesterday",
        // weekdays
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "mon",
        "tue",
        "tues",
        "wed",
        "thu",
        "thurs",
        "fri",
        "sat",
        "sun",
        // recurrence
        "every",
        "each",
        "daily",
        "weekly",
        "biweekly",
        "monthly",
        "yearly",
        "annually",
        // prose markers
        "project",
        "pro",
        "proj",
        "context",
        "ctx",
        "priority",
        "pri",
        "prio",
        "before",
        "starting",
        "due",
        "by",
        "until",
    ];

    for w in &words {
        if SINGLE_TRIGGERS.contains(w) {
            return true;
        }
        if parse_month(w).is_some() {
            return true;
        }
    }

    // Clock times: "at 15:30", "3pm", "at 9 am".
    for i in 0..words.len() {
        if match_clock(&words, i, i > 0 && words[i - 1] == "at").is_some() {
            return true;
        }
    }

    // Multi-word: "in N (day|week|month|year)s?"
    for i in 0..words.len() {
        if words[i] == "in" && i + 2 < words.len() {
            let n = words[i + 1]
                .parse::<u32>()
                .ok()
                .or_else(|| word_number(words[i + 1]));
            let unit = unit_char(words[i + 2]);
            if n.is_some() && unit.is_some() {
                return true;
            }
        }
    }

    // Multi-word: "<day> of (the|next) month", as in "the first of the month"
    // or "the 15th of next month". None of these words is a trigger alone,
    // and the day must be there: "employee of the month" is not a date.
    if words.windows(4).any(|w| {
        parse_day_ordinal(w[0]).is_some()
            && w[1] == "of"
            && matches!(w[2], "the" | "next")
            && w[3] == "month"
    }) {
        return true;
    }

    // Multi-word: a marker before "the <ordinal>", as in "on the 15th" or
    // "until the 31st". A bare number is no date after `on` ("work on the 2
    // drafts"), and the other markers already trigger alone.
    if words.windows(3).any(|w| {
        (w[0] == "on" || DUE_MARKERS.contains(&w[0]))
            && w[1] == "the"
            && w[2].parse::<u32>().is_err()
            && parse_day_ordinal(w[2]).is_some()
    }) {
        return true;
    }

    // Multi-word: an ISO date after `on` ("Party on 2027-01-05"). The other
    // markers already trigger alone; a bare mid-line ISO date does not.
    words
        .windows(2)
        .any(|w| w[0] == "on" && NaiveDate::parse_from_str(w[1], "%Y-%m-%d").is_ok())
}

// ---------------------------------------------------------------------------
// Scratch buffer: tracks consumed byte ranges across all passes.
// ---------------------------------------------------------------------------

struct Scratch<'a> {
    text: &'a str,
    /// ASCII-lowercased copy of `text`. Lowercasing only ASCII letters keeps
    /// byte indices aligned between `text` and `lower`, so a range valid in
    /// one is valid in the other.
    lower: String,
    consumed: Vec<bool>,
    /// Cached word ranges over the original text. Recomputed via
    /// `live_words()` each pass — cheap since inputs are short.
    word_cache: Vec<(usize, usize)>,
}

impl<'a> Scratch<'a> {
    fn new(text: &'a str) -> Self {
        let lower = ascii_lower(text);
        let consumed = vec![false; text.len()];
        let word_cache = compute_words(text);
        Self {
            text,
            lower,
            consumed,
            word_cache,
        }
    }

    /// Returns `true` if every byte in `[start, end)` is unconsumed. A
    /// fully-consumed word counts as gone for subsequent passes.
    fn is_live(&self, start: usize, end: usize) -> bool {
        (start..end).all(|i| !self.consumed.get(i).copied().unwrap_or(true))
    }

    fn mark(&mut self, start: usize, end: usize) {
        let end = end.min(self.consumed.len());
        for slot in self.consumed[start..end].iter_mut() {
            *slot = true;
        }
    }

    /// Lower-case slice with trailing punctuation stripped — what most pattern
    /// matchers want to compare against.
    fn word_lc(&self, range: (usize, usize)) -> &str {
        self.lower[range.0..range.1].trim_end_matches([',', '.', ';', ':', '!', '?'])
    }

    /// Original-case slice with trailing punctuation stripped — used when the
    /// extracted value needs to round-trip (e.g. tag names).
    fn word_orig(&self, range: (usize, usize)) -> &str {
        self.text[range.0..range.1].trim_end_matches([',', '.', ';', ':', '!', '?'])
    }

    /// Remaining body text after stripping consumed bytes and collapsing
    /// whitespace. Leading/trailing connector words ("and", "it's", …) are
    /// also dropped so the body reads cleanly.
    fn remaining_cleaned(&self) -> String {
        let mut buf = String::new();
        let mut prev_space = true;
        for (i, c) in self.text.char_indices() {
            let is_consumed = self.consumed.get(i).copied().unwrap_or(false);
            if is_consumed || c.is_whitespace() {
                if !prev_space {
                    buf.push(' ');
                    prev_space = true;
                }
            } else {
                buf.push(c);
                prev_space = false;
            }
        }
        let mut tokens: Vec<&str> = buf.split_whitespace().collect();
        let is_connector = |t: &str| {
            let cleaned = t
                .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '!' | '?'))
                .to_ascii_lowercase();
            matches!(
                cleaned.as_str(),
                "and" | "or" | "but" | "it's" | "its" | "that" | "which" | ""
            )
        };
        let end = tokens.len() - tokens.iter().rev().take_while(|t| is_connector(t)).count();
        tokens.truncate(end);
        let start = tokens.iter().take_while(|t| is_connector(t)).count();
        let joined = tokens[start..].join(" ");
        joined
            .trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':') || c.is_whitespace())
            .to_string()
    }
}

fn ascii_lower(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect()
}

fn compute_words(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut last_end = 0;
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            if let Some(st) = start.take() {
                out.push((st, i));
            }
        } else if start.is_none() {
            start = Some(i);
        }
        last_end = i + c.len_utf8();
    }
    if let Some(st) = start {
        out.push((st, last_end));
    }
    out
}

// ---------------------------------------------------------------------------
// Pass 0: leading "(X) " priority and todo.txt creation date prefix
// ---------------------------------------------------------------------------

/// Strip a leading `(X) ` priority token if the user typed canonical priority
/// syntax inside an otherwise prose buffer (e.g. `"(A) Buy milk tomorrow"`).
/// Without this, the `(A)` survives into the body — saving still works because
/// `todo::parse_line` strips it on re-parse, but `format_as_todo_txt` would
/// emit `"(A) Buy milk ..."` with the priority living *in the body*, and any
/// subsequent priority word in the prose would double up the prefix.
///
/// A creation date right after it (or at the very start) is the same todo.txt
/// prefix `todo::body_after_priority` skips: when it is not in the future it
/// is kept as the creation date and hidden from the date pass, which would
/// otherwise take it as the due date ahead of the real date phrase. A future
/// leading date ("2026-12-24 Christmas party") stays live: it is the due date.
fn pass_leading_prefix(scratch: &mut Scratch, p: &mut ParsedNl, today: NaiveDate) {
    if let Some(prio) = leading_priority(scratch.text) {
        p.priority = Some(prio);
        scratch.mark(0, 4);
    }
    if let Some(((s, e), d)) = leading_date(scratch.text)
        && d <= today
    {
        p.created = Some(d);
        scratch.mark(s, e);
    }
}

/// The letter of a `(X) ` priority token at the very start of `text`.
fn leading_priority(text: &str) -> Option<char> {
    match text.as_bytes() {
        [b'(', c, b')', b' ', ..] if c.is_ascii_uppercase() => Some(char::from(*c)),
        _ => None,
    }
}

/// The ISO date that is the first word of `text` after an optional `(X) `
/// priority: its byte range and value.
fn leading_date(text: &str) -> Option<((usize, usize), NaiveDate)> {
    let from = if leading_priority(text).is_some() {
        4
    } else {
        0
    };
    let rest = &text[from..];
    let s = from + rest.len() - rest.trim_start().len();
    let w = text[s..].split_whitespace().next()?;
    if w.len() != 10 || !todo::starts_with_iso_date(w) {
        return None;
    }
    let d = NaiveDate::parse_from_str(w, "%Y-%m-%d").ok()?;
    Some(((s, s + w.len()), d))
}

// ---------------------------------------------------------------------------
// Pass 1: sigiled tokens (+proj, @ctx)
// ---------------------------------------------------------------------------

fn pass_sigiled(scratch: &mut Scratch, p: &mut ParsedNl) {
    let words = scratch.word_cache.clone();
    for (s, e) in words {
        if !scratch.is_live(s, e) {
            continue;
        }
        let tok = scratch.word_orig((s, e));
        if let Some(name) = tok.strip_prefix('+') {
            if push_unique(&mut p.projects, name) {
                scratch.mark(s, e);
            }
        } else if let Some(name) = tok.strip_prefix('@')
            && push_unique(&mut p.contexts, name)
        {
            scratch.mark(s, e);
        }
    }
}

/// Record `name` once. Returns whether it is a valid tag name; a stray `@`
/// or `+10:30` is not one and stays in the body.
fn push_unique(out: &mut Vec<String>, name: &str) -> bool {
    if !todo::is_valid_tag_name(name) {
        return false;
    }
    if !out.iter().any(|x| x == name) {
        out.push(name.to_string());
    }
    true
}

// ---------------------------------------------------------------------------
// Pass 2: threshold ("show N (day|week|month)s? before [the] [due [date]]")
// ---------------------------------------------------------------------------

fn pass_threshold(scratch: &mut Scratch, p: &mut ParsedNl) {
    let words = scratch.word_cache.clone();
    let mut i = 0;
    while i + 2 < words.len() {
        if !scratch.is_live(words[i].0, words[i].1) {
            i += 1;
            continue;
        }
        let Some(n) = parse_number(scratch.word_lc(words[i])) else {
            i += 1;
            continue;
        };
        let Some(unit) = unit_char(scratch.word_lc(words[i + 1])) else {
            i += 1;
            continue;
        };
        // Only d/w/m for threshold (years are not in the t: grammar).
        if !matches!(unit, 'd' | 'w' | 'm') {
            i += 1;
            continue;
        }
        if scratch.word_lc(words[i + 2]) != "before" {
            i += 1;
            continue;
        }

        // Look backward for "show [the (todo|task|item)] [me|it]" preamble.
        let mut start_word = i;
        const PREAMBLE: &[&str] = &["show", "the", "todo", "task", "item", "me", "it"];
        let mut saw_show = false;
        while start_word > 0 {
            let w = scratch.word_lc(words[start_word - 1]);
            if PREAMBLE.contains(&w) {
                if w == "show" {
                    saw_show = true;
                }
                start_word -= 1;
            } else {
                break;
            }
        }
        if !saw_show {
            start_word = i;
        }

        // Look forward through "[the] [due] [date]".
        let mut end_word = i + 3;
        const TRAILERS: &[&str] = &["the", "due", "date"];
        while end_word < words.len() {
            let w = scratch.word_lc(words[end_word]);
            if TRAILERS.contains(&w) {
                end_word += 1;
            } else {
                break;
            }
        }

        let start_byte = words[start_word].0;
        let end_byte = words[end_word - 1].1;
        scratch.mark(start_byte, end_byte);
        p.threshold = Some(format!("-{n}{unit}"));
        return;
    }
}

fn parse_number(s: &str) -> Option<u32> {
    if let Ok(n) = s.parse::<u32>() {
        return Some(n);
    }
    word_number(s)
}

fn word_number(s: &str) -> Option<u32> {
    Some(match s {
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        _ => return None,
    })
}

fn unit_char(s: &str) -> Option<char> {
    Some(match s {
        "day" | "days" => 'd',
        "week" | "weeks" => 'w',
        "month" | "months" => 'm',
        "year" | "years" => 'y',
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Pass 3: recurrence
// ---------------------------------------------------------------------------

fn pass_recurrence(scratch: &mut Scratch, p: &mut ParsedNl) -> Option<Weekday> {
    let words = scratch.word_cache.clone();
    for i in 0..words.len() {
        if !scratch.is_live(words[i].0, words[i].1) {
            continue;
        }
        let w = scratch.word_lc(words[i]);
        let standalone = match w {
            "daily" => Some(("+1d".to_string(), 1, None)),
            "weekly" => Some(("+1w".to_string(), 1, None)),
            "biweekly" => Some(("+2w".to_string(), 1, None)),
            "monthly" => Some(("+1m".to_string(), 1, None)),
            "yearly" | "annually" => Some(("+1y".to_string(), 1, None)),
            _ => None,
        };
        let (rec, count, wh) = if let Some(s) = standalone {
            s
        } else if w == "every" || w == "each" {
            match parse_every_phrase(scratch, &words, i) {
                Some(v) => v,
                None => continue,
            }
        } else {
            continue;
        };
        let start_byte = words[i].0;
        let end_byte = words[i + count - 1].1;
        scratch.mark(start_byte, end_byte);
        p.rec = Some(rec);
        return wh;
    }
    None
}

/// Parse `every <...>` starting at index `i`. Returns `(rec_value, word_count, weekday_hint)`
/// on success. `word_count` includes `every` itself.
fn parse_every_phrase(
    scratch: &Scratch,
    words: &[(usize, usize)],
    i: usize,
) -> Option<(String, usize, Option<Weekday>)> {
    if i + 1 >= words.len() {
        return None;
    }
    let w1 = scratch.word_lc(words[i + 1]);

    if w1 == "weekday" {
        return Some(("+1b".to_string(), 2, None));
    }

    if w1 == "business" {
        if i + 2 < words.len() {
            let w2 = scratch.word_lc(words[i + 2]);
            if w2 == "day" || w2 == "days" {
                return Some(("+1b".to_string(), 3, None));
            }
        }
        return None;
    }

    if w1 == "other" {
        if i + 2 >= words.len() {
            return None;
        }
        let w2 = scratch.word_lc(words[i + 2]);
        if let Some(wd) = parse_weekday(w2) {
            return Some(("+2w".to_string(), 3, Some(wd)));
        }
        let unit = match w2 {
            "day" | "days" => 'd',
            "week" | "weeks" => 'w',
            "month" | "months" => 'm',
            "year" | "years" => 'y',
            _ => return None,
        };
        return Some((format!("+2{unit}"), 3, None));
    }

    if let Some(wd) = parse_weekday(w1) {
        return Some(("+1w".to_string(), 2, Some(wd)));
    }

    if let Some(n) = parse_number(w1) {
        if i + 2 >= words.len() {
            return None;
        }
        let unit = match scratch.word_lc(words[i + 2]) {
            "day" | "days" => 'd',
            "week" | "weeks" => 'w',
            "month" | "months" => 'm',
            "year" | "years" => 'y',
            _ => return None,
        };
        return Some((format!("+{n}{unit}"), 3, None));
    }

    let unit = match w1 {
        "day" => 'd',
        "week" => 'w',
        "month" => 'm',
        "year" => 'y',
        _ => return None,
    };
    Some((format!("+1{unit}"), 2, None))
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "monday" | "mon" => Weekday::Mon,
        "tuesday" | "tue" | "tues" => Weekday::Tue,
        "wednesday" | "wed" => Weekday::Wed,
        "thursday" | "thu" | "thurs" => Weekday::Thu,
        "friday" | "fri" => Weekday::Fri,
        "saturday" | "sat" => Weekday::Sat,
        "sunday" | "sun" => Weekday::Sun,
        _ => return None,
    })
}

/// Weekday abbreviations that are also English words ("buy sun cream", "the
/// chair I sat on"). Bare, they only read as a date when the phrase stands
/// alone; see [`standalone_date`].
fn is_ambiguous_weekday(s: &str) -> bool {
    matches!(s, "sun" | "sat" | "wed" | "mon")
}

/// Markers that always introduce a date, even before a mid-phrase `the
/// <ordinal>` ("by the 15th with receipts"). `on` is left out: "work on the
/// second draft" is not a date.
const DUE_MARKERS: &[&str] = &["by", "due", "before", "until"];

/// Words opening a clause after a date: "Lunch wed with Sam", "Meeting mon
/// at 9", "by the 15th with receipts".
const CLAUSE_WORDS: &[&str] = &["at", "with", "for"];

/// Words that make the next word a noun: "Ask the Sat tutor", "into the sun".
const DETERMINERS: &[&str] = &["the", "a", "an", "my", "our", "your", "his", "her", "their"];

/// Words that introduce a date phrase. A weekday abbreviation or `may` right
/// after one ("on sat", "by may 5") is a date.
const DATE_MARKERS: &[&str] = &[
    "on", "by", "due", "next", "this", "until", "before", "starting",
];

fn ends_with_punct(scratch: &Scratch, (s, e): (usize, usize)) -> bool {
    scratch.lower[s..e].ends_with([',', '.', ';', ':', '!', '?'])
}

/// Whether the phrase ending before `words[end]` ends its clause: it is the
/// last word, its last word carries punctuation ("the first,"), or only
/// words an earlier pass already extracted follow (a time, a recurrence).
/// Extracted `+`/`@` tags are skipped over, since they sit anywhere in a
/// line: "the first +book chapter" is still not a date.
fn phrase_ends(scratch: &Scratch, words: &[(usize, usize)], end: usize) -> bool {
    if end > 0 && ends_with_punct(scratch, words[end - 1]) {
        return true;
    }
    let mut j = end;
    while let Some(&w) = words.get(j) {
        if scratch.is_live(w.0, w.1) {
            return false;
        }
        if !matches!(scratch.lower.as_bytes()[w.0], b'+' | b'@') || ends_with_punct(scratch, w) {
            return true;
        }
        j += 1;
    }
    true
}

/// Whether `words[k]` is an `of` left dangling before words an earlier pass
/// extracted, as in "the 1st of every month" once "every month" is a
/// recurrence.
fn dangling_of(scratch: &Scratch, words: &[(usize, usize)], k: usize) -> bool {
    words.get(k).is_some_and(|&w| {
        scratch.is_live(w.0, w.1) && scratch.word_lc(w) == "of" && !ends_with_punct(scratch, w)
    }) && words
        .get(k + 1)
        .is_some_and(|&w| !scratch.is_live(w.0, w.1))
        && phrase_ends(scratch, words, k + 1)
}

/// The nearest live word before `words[i]`, if any.
fn prev_live(scratch: &Scratch, words: &[(usize, usize)], i: usize) -> Option<(usize, usize)> {
    words[..i]
        .iter()
        .rev()
        .find(|w| scratch.is_live(w.0, w.1))
        .copied()
}

/// Whether `words[i]` follows a run of at most [`MAX_MARKERS`] live
/// [`CONSUMED_MARKERS`] holding one of [`DUE_MARKERS`]: "by the 5", "due on
/// the 5". Punctuation after a marker ends the run.
fn follows_due_marker(scratch: &Scratch, words: &[(usize, usize)], i: usize) -> bool {
    let mut j = i;
    for _ in 0..MAX_MARKERS {
        let Some(k) = (0..j)
            .rev()
            .find(|&k| scratch.is_live(words[k].0, words[k].1))
        else {
            return false;
        };
        let lc = scratch.word_lc(words[k]);
        if !CONSUMED_MARKERS.contains(&lc) || ends_with_punct(scratch, words[k]) {
            return false;
        }
        if DUE_MARKERS.contains(&lc) {
            return true;
        }
        j = k;
    }
    false
}

/// Whether the phrase `words[start..end]` reads as a date even though its
/// key word `words[key]` is also plain English (`sat`, `may`).
///
/// A date marker introducing it is always enough, skipping a leading "the"
/// ("by the 2nd of may"). Otherwise a determiner right before it makes it a
/// noun ("Ask the Sat tutor"). Strong evidence, enough on any scan: another
/// weekday follows ("gym mon wed fri"). The weak evidence below only counts
/// when `lenient`, which [`pass_date`] sets only once the line turned out to
/// hold no other date ("Buy Sun cream tomorrow" is due tomorrow):
/// - it ends its clause ("Picnic sat");
/// - `at` and a time follow ("Call mom sun at noon");
/// - a clause follows ("Lunch wed with Sam"), except for the task's first
///   word ("wed at the church") and for `sat`/`sun`, which are mostly a verb
///   and a noun there ("We sat with Bob");
/// - the key word is capitalised ("Dentist Wed"), except as the first word
///   of the task ("Mon ami called") unless it is `May` before a day
///   ("May 15").
///
/// The task's first word may follow line prefix words and extracted
/// `+`/`@` tags ("@work Mon ami called").
fn standalone_date(
    scratch: &Scratch,
    words: &[(usize, usize)],
    start: usize,
    end: usize,
    key: usize,
    lenient: bool,
) -> bool {
    let mut j = start;
    while j > 0 {
        let prev = words[j - 1];
        let lc = scratch.word_lc(prev);
        if !scratch.is_live(prev.0, prev.1) || lc == "the" {
            j -= 1;
            continue;
        }
        if DATE_MARKERS.contains(&lc) && !ends_with_punct(scratch, prev) {
            return true;
        }
        break;
    }
    if key == start
        && prev_live(scratch, words, key).is_some_and(|w| DETERMINERS.contains(&scratch.word_lc(w)))
    {
        return false;
    }
    let next = (end..words.len()).find(|&j| scratch.is_live(words[j].0, words[j].1));
    let next_lc = next.map(|j| scratch.word_lc(words[j]));
    if next_lc.is_some_and(|w| parse_weekday(w).is_some()) {
        return true;
    }
    if !lenient {
        return false;
    }
    if phrase_ends(scratch, words, end) {
        return true;
    }
    if next_lc == Some("at")
        && let Some(&w) = next.and_then(|j| words.get(j + 1))
        && scratch.is_live(w.0, w.1)
        && is_time_word(scratch.word_lc(w))
    {
        return true;
    }
    let first = words[..key].iter().all(|&w| {
        is_prefix_word(scratch, w)
            || (!scratch.is_live(w.0, w.1) && matches!(scratch.lower.as_bytes()[w.0], b'+' | b'@'))
    });
    let key_lc = scratch.word_lc(words[key]);
    if !first
        && !matches!(key_lc, "sat" | "sun")
        && next_lc.is_some_and(|w| CLAUSE_WORDS.contains(&w))
    {
        return true;
    }
    if !scratch.text.as_bytes()[words[key].0].is_ascii_uppercase() {
        return false;
    }
    !first
        || (key_lc == "may"
            && words
                .get(key + 1)
                .is_some_and(|&w| parse_day_ordinal(scratch.word_lc(w)).is_some()))
}

/// A time of day after `at`, extracted or not: `9`, `15:30`, `3pm`, `noon`.
fn is_time_word(w: &str) -> bool {
    matches!(w, "noon" | "midnight")
        || parse_clock(w).is_some()
        || (w.len() <= 2 && w.parse::<u32>().is_ok_and(|h| h <= 23))
}

/// A todo.txt line prefix word: `(A)` priority or an ISO creation date.
fn is_prefix_word(scratch: &Scratch, (s, e): (usize, usize)) -> bool {
    let w = &scratch.text[s..e];
    let b = w.as_bytes();
    (b.len() == 3 && b[0] == b'(' && b[1].is_ascii_uppercase() && b[2] == b')')
        || (w.len() == 10 && todo::starts_with_iso_date(w))
}

/// Next `month`/`day` on or after `today`. Searches eight years ahead so Feb
/// 29 resolves to the next leap year rather than a past or missing date.
fn next_annual(today: NaiveDate, month: u32, day: u32) -> Option<NaiveDate> {
    (0..=8)
        .filter_map(|k| NaiveDate::from_ymd_opt(today.year() + k, month, day))
        .find(|d| *d >= today)
}

// ---------------------------------------------------------------------------
// Pass 4: time of day ("at 3pm", "at 15:30", "9:30am", "at 9 am")
// ---------------------------------------------------------------------------

fn pass_time(scratch: &mut Scratch, p: &mut ParsedNl) {
    let words = scratch.word_cache.clone();
    for i in 0..words.len() {
        if !scratch.is_live(words[i].0, words[i].1) {
            continue;
        }
        let after_at = scratch.word_lc(words[i]) == "at";
        let first = if after_at { i + 1 } else { i };
        let live: Vec<&str> = words[first..]
            .iter()
            .take(2)
            .take_while(|w| scratch.is_live(w.0, w.1))
            .map(|&w| scratch.word_lc(w))
            .collect();
        if let Some((time, count)) = match_clock(&live, 0, after_at) {
            scratch.mark(words[i].0, words[first + count - 1].1);
            p.due_time = Some(time);
            return;
        }
    }
}

/// Match a clock time at `words[i]`, returning it and the words consumed.
/// `am`/`pm` forms (`3pm`, `9:30am`, `9 am`) always match; a bare 24h
/// `HH:MM` only after `at`, so stray ratios and scores stay body text.
fn match_clock(words: &[&str], i: usize, after_at: bool) -> Option<(NaiveTime, usize)> {
    let w = *words.get(i)?;
    if let Some(&m) = words.get(i + 1)
        && matches!(m, "am" | "pm")
        && let Some(t) = parse_clock(&format!("{w}{m}"))
    {
        return Some((t, 2));
    }
    let t = parse_clock(w)?;
    if after_at || w.ends_with("am") || w.ends_with("pm") {
        Some((t, 1))
    } else {
        None
    }
}

/// `15:30`, `3pm`, `3:30pm`, `12am` → time of day. Lowercase input.
fn parse_clock(s: &str) -> Option<NaiveTime> {
    let (num, pm) = match (s.strip_suffix("am"), s.strip_suffix("pm")) {
        (Some(n), _) => (n, Some(false)),
        (_, Some(n)) => (n, Some(true)),
        _ => (s, None),
    };
    let (h, m) = match num.split_once(':') {
        Some((h, m)) if m.len() == 2 => (h, m),
        Some(_) => return None,
        None if pm.is_some() => (num, "00"),
        None => return None,
    };
    let digits = |x: &str| (1..=2).contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit());
    if !digits(h) || !digits(m) {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    let h = match pm {
        Some(_) if !(1..=12).contains(&h) => return None,
        Some(pm) => h % 12 + if pm { 12 } else { 0 },
        None => h,
    };
    NaiveTime::from_hms_opt(h, m, 0)
}

// ---------------------------------------------------------------------------
// Pass 5: date
// ---------------------------------------------------------------------------

/// Ambiguous words (`sun`, `may`, …) only take weak evidence when the line
/// has no other date, so a second scan relaxes them: "Buy Sun cream
/// tomorrow" is due tomorrow, "Picnic sat" on Saturday. Otherwise the first
/// date phrase wins; any later one stays in the text.
fn pass_date(
    scratch: &mut Scratch,
    p: &mut ParsedNl,
    today: NaiveDate,
    weekday_hint: Option<Weekday>,
) {
    let words = scratch.word_cache.clone();
    let found = [false, true].into_iter().find_map(|lenient| {
        (0..words.len())
            .filter(|&i| scratch.is_live(words[i].0, words[i].1))
            .find_map(|i| {
                let (date, count) = match_date_at(scratch, &words, i, today, lenient)?;
                Some((i, date, count))
            })
    });
    if let Some((i, date, count)) = found {
        scratch.mark(words[i].0, words[i + count - 1].1);
        p.due = Some(date);
        return;
    }
    if let Some(wd) = weekday_hint
        && let Some(d) = next_weekday(today, wd, true)
    {
        p.due = Some(d);
    }
}

/// Words that introduce a date phrase and are consumed with it: "due April
/// 15", "on Friday", "by the 15th", "starting Friday", "before December 5".
/// Any "before" still standing in the date pass was not part of a threshold
/// ("N <unit> before [trailers]").
const CONSUMED_MARKERS: &[&str] = &["starting", "on", "due", "by", "before", "until"];

/// Most markers one date phrase stacks ("due on the 5th"). A longer run is
/// not a date phrase, which also keeps the work per word constant.
const MAX_MARKERS: usize = 3;

/// Try every supported date phrase starting at `words[i]`, after a run of
/// [`CONSUMED_MARKERS`] (live words only). Returns the resolved date and the
/// number of words to consume, skipped words included. `lenient` admits
/// weak evidence for ambiguous words; see [`standalone_date`].
fn match_date_at(
    scratch: &Scratch,
    words: &[(usize, usize)],
    i: usize,
    today: NaiveDate,
    lenient: bool,
) -> Option<(NaiveDate, usize)> {
    let mut j = i;
    let mut markers = 0;
    while CONSUMED_MARKERS.contains(&scratch.word_lc(words[j])) {
        markers += 1;
        if markers > MAX_MARKERS {
            return None;
        }
        j += 1;
        while j < words.len() && !scratch.is_live(words[j].0, words[j].1) {
            j += 1;
        }
        if j >= words.len() {
            return None;
        }
    }
    let (d, count) = match_phrase_at(scratch, words, j, today, lenient)?;
    Some((d, j - i + count))
}

/// A date phrase starting at `words[i]`, which is not a marker.
fn match_phrase_at(
    scratch: &Scratch,
    words: &[(usize, usize)],
    i: usize,
    today: NaiveDate,
    lenient: bool,
) -> Option<(NaiveDate, usize)> {
    let w = scratch.word_lc(words[i]);

    if let Ok(d) = NaiveDate::parse_from_str(w, "%Y-%m-%d") {
        return Some((d, 1));
    }

    if w == "today" || w == "tonight" {
        return Some((today, 1));
    }
    if w == "tomorrow" {
        return Some((today.checked_add_days(Days::new(1))?, 1));
    }
    if w == "yesterday" {
        return Some((today.checked_sub_days(Days::new(1))?, 1));
    }

    if (w == "this" || w == "next")
        && i + 1 < words.len()
        && let Some(wd) = parse_weekday(scratch.word_lc(words[i + 1]))
    {
        let strict = w == "next";
        if let Some(d) = next_weekday(today, wd, strict) {
            return Some((d, 2));
        }
    }

    if let Some(wd) = parse_weekday(w)
        && (!is_ambiguous_weekday(w) || standalone_date(scratch, words, i, i + 1, i, lenient))
        && let Some(d) = next_weekday(today, wd, false)
    {
        return Some((d, 1));
    }

    // "in N <unit>s?"
    if w == "in"
        && i + 2 < words.len()
        && let Some(n) = parse_number(scratch.word_lc(words[i + 1]))
    {
        let unit = scratch.word_lc(words[i + 2]);
        if let Some(d) = advance_from(today, n, unit) {
            return Some((d, 3));
        }
    }

    // "N <unit>s? from (now|today)"
    if let Some(n) = parse_number(w)
        && i + 3 < words.len()
    {
        let unit = scratch.word_lc(words[i + 1]);
        let from = scratch.word_lc(words[i + 2]);
        let nowt = scratch.word_lc(words[i + 3]);
        if from == "from"
            && (nowt == "now" || nowt == "today")
            && let Some(d) = advance_from(today, n, unit)
        {
            return Some((d, 4));
        }
    }

    // "MONTH D[ord]?(, YYYY)?". `may` is also a verb ("you may 2x it"), so
    // it needs the phrase to stand alone.
    if let Some(month) = parse_month(w)
        && i + 1 < words.len()
        && let Some(day) = parse_day_ordinal(scratch.word_lc(words[i + 1]))
    {
        let (date, consumed) = match try_parse_year(scratch, words, i + 2) {
            Some(y) => (NaiveDate::from_ymd_opt(y, month, day), 3),
            None => (next_annual(today, month, day), 2),
        };
        if let Some(d) = date
            && (w != "may" || standalone_date(scratch, words, i, i + consumed, i, lenient))
        {
            return Some((d, consumed));
        }
    }

    // "D[ord] (of)? MONTH(, YYYY)?"
    if let Some(found) = match_day_of_month_name(scratch, words, i, today, lenient) {
        return Some(found);
    }

    if w == "the"
        && i + 1 < words.len()
        && let Some(day) = parse_day_ordinal(scratch.word_lc(words[i + 1]))
    {
        // "the 15th of June": the named month wins over the bare ordinal.
        if let Some((d, count)) = match_day_of_month_name(scratch, words, i + 1, today, lenient) {
            return Some((d, 1 + count));
        }
        // "the (Nth|first|...) (of (the|next) month)?". Without the month
        // tail the ordinal must end the phrase ("on the first," is a date,
        // "the first draft" is not). After a due marker it may also open a
        // clause ("by the 15th with receipts"), but a noun after it keeps it
        // an adjective ("before the first frost"). An `of` dangling before
        // an extracted recurrence ("the 1st of every month") ends the phrase
        // and goes with it. A bare cardinal needs the tail or a due marker at
        // the end of the phrase: "the 15 of the month" is a date, "the 2
        // drafts" is not.
        let (date, consumed) = resolve_ordinal_month_phrase(scratch, words, i + 2, today, day);
        if consumed > 0 {
            return Some((date, 2 + consumed));
        }
        let cardinal = scratch.word_lc(words[i + 1]).parse::<u32>().is_ok();
        let marked = follows_due_marker(scratch, words, i);
        let of = usize::from(dangling_of(scratch, words, i + 2));
        let ends = of == 1 || phrase_ends(scratch, words, i + 2);
        let clause = words[i + 2..]
            .iter()
            .find(|w| scratch.is_live(w.0, w.1))
            .is_some_and(|&w| CLAUSE_WORDS.contains(&scratch.word_lc(w)));
        if (ends && (marked || !cardinal)) || (marked && !cardinal && clause) {
            return Some((date, 2 + of));
        }
    }

    // "D[ord] of (the|next) month", as in "first of next month" or "15th of
    // the month": the phrase detection triggers on, without a leading "the".
    if let Some(day) = parse_day_ordinal(w) {
        let (date, consumed) = resolve_ordinal_month_phrase(scratch, words, i + 1, today, day);
        if consumed > 0 {
            return Some((date, 1 + consumed));
        }
    }

    None
}

/// "D[ord] (of)? MONTH(, YYYY)?" starting at `words[i]`, as in "15th of
/// June" or "3 May 2027". Without a year, a date already past this year
/// rolls to its next occurrence.
fn match_day_of_month_name(
    scratch: &Scratch,
    words: &[(usize, usize)],
    i: usize,
    today: NaiveDate,
    lenient: bool,
) -> Option<(NaiveDate, usize)> {
    let day = parse_day_ordinal(scratch.word_lc(words[i]))?;
    let mut j = i + 1;
    if j < words.len() && scratch.word_lc(words[j]) == "of" {
        j += 1;
    }
    if j >= words.len() {
        return None;
    }
    let month_word = scratch.word_lc(words[j]);
    let month = parse_month(month_word)?;
    let (d, year_extra) = match try_parse_year(scratch, words, j + 1) {
        Some(y) => (NaiveDate::from_ymd_opt(y, month, day)?, 1),
        None => (next_annual(today, month, day)?, 0),
    };
    let end = j + 1 + year_extra;
    // "2 may not be enough": `may` the verb, not May 2.
    if month_word == "may" && !standalone_date(scratch, words, i, end, j, lenient) {
        return None;
    }
    Some((d, end - i))
}

fn try_parse_year(scratch: &Scratch, words: &[(usize, usize)], i: usize) -> Option<i32> {
    if i >= words.len() {
        return None;
    }
    // `word_lc` already strips trailing punctuation, which handles the
    // common "April 15, 2026" shape (the comma sticks to "15,").
    let y: i32 = scratch.word_lc(words[i]).parse().ok()?;
    if (1900..=9999).contains(&y) {
        Some(y)
    } else {
        None
    }
}

fn resolve_ordinal_month_phrase(
    scratch: &Scratch,
    words: &[(usize, usize)],
    j: usize,
    today: NaiveDate,
    day: u32,
) -> (NaiveDate, usize) {
    // After the ordinal: optional "of (the|next) month".
    let mut extra = 0;
    let mut next_month = false;
    if j < words.len() && scratch.word_lc(words[j]) == "of" {
        if j + 2 < words.len() {
            let w1 = scratch.word_lc(words[j + 1]);
            let w2 = scratch.word_lc(words[j + 2]);
            if (w1 == "the" || w1 == "next") && w2 == "month" {
                if w1 == "next" {
                    next_month = true;
                }
                extra = 3;
            }
        }
        if extra == 0 && j + 1 < words.len() && scratch.word_lc(words[j + 1]) == "month" {
            extra = 2;
        }
    }

    let resolved = if next_month {
        // The user named the month, so stay in it: clamp to its last day
        // (the 31st of next month in March is April 30).
        let month = today.checked_add_months(Months::new(1)).unwrap_or(today);
        (1..=day)
            .rev()
            .find_map(|d| NaiveDate::from_ymd_opt(month.year(), month.month(), d))
            .unwrap_or(month)
    } else {
        // First day `day` from this month on that isn't in the past,
        // skipping months that lack it (the 31st in April, the 29th in a
        // non-leap February). Any day in 1..=31 recurs within a few months,
        // so the bounded scan always finds one for a valid ordinal.
        (0..12)
            .filter_map(|k| today.checked_add_months(Months::new(k)))
            .filter_map(|m| NaiveDate::from_ymd_opt(m.year(), m.month(), day))
            .find(|d| *d >= today)
            .unwrap_or(today)
    };
    (resolved, extra)
}

fn advance_from(today: NaiveDate, n: u32, unit: &str) -> Option<NaiveDate> {
    let unit_char = unit_char(unit)?;
    match unit_char {
        'd' => today.checked_add_days(Days::new(u64::from(n))),
        'w' => today.checked_add_days(Days::new(u64::from(n) * 7)),
        'm' => today.checked_add_months(Months::new(n)),
        'y' => today.checked_add_months(Months::new(n.checked_mul(12)?)),
        _ => None,
    }
}

/// Next occurrence of `target` weekday. With `strict = true`, today is
/// skipped (so "every monday" on a Monday rolls forward by 7 days).
fn next_weekday(today: NaiveDate, target: Weekday, strict: bool) -> Option<NaiveDate> {
    let cur = today.weekday().num_days_from_monday();
    let tgt = target.num_days_from_monday();
    let mut diff = (tgt + 7 - cur) % 7;
    if diff == 0 && strict {
        diff = 7;
    }
    today.checked_add_days(Days::new(u64::from(diff)))
}

fn parse_month(s: &str) -> Option<u32> {
    Some(match s {
        "january" | "jan" => 1,
        "february" | "feb" => 2,
        "march" | "mar" => 3,
        "april" | "apr" => 4,
        "may" => 5,
        "june" | "jun" => 6,
        "july" | "jul" => 7,
        "august" | "aug" => 8,
        "september" | "sep" | "sept" => 9,
        "october" | "oct" => 10,
        "november" | "nov" => 11,
        "december" | "dec" => 12,
        _ => return None,
    })
}

fn parse_day_ordinal(s: &str) -> Option<u32> {
    if let Ok(n) = s.parse::<u32>() {
        if (1..=31).contains(&n) {
            return Some(n);
        }
        return None;
    }
    // "1st", "2nd", "3rd", "15th". strip_suffix matches by content, so it is
    // char-boundary safe — a word ending in a multibyte char (e.g. "дня)")
    // simply won't match an ASCII ordinal suffix instead of panicking.
    if let Some(num) = ["st", "nd", "rd", "th"]
        .iter()
        .find_map(|suf| s.strip_suffix(suf))
        && let Ok(n) = num.parse::<u32>()
        && (1..=31).contains(&n)
    {
        return Some(n);
    }
    Some(match s {
        "first" => 1,
        "second" => 2,
        "third" => 3,
        "fourth" => 4,
        "fifth" => 5,
        "sixth" => 6,
        "seventh" => 7,
        "eighth" => 8,
        "ninth" => 9,
        "tenth" => 10,
        "eleventh" => 11,
        "twelfth" => 12,
        "thirteenth" => 13,
        "fourteenth" => 14,
        "fifteenth" => 15,
        "sixteenth" => 16,
        "seventeenth" => 17,
        "eighteenth" => 18,
        "nineteenth" => 19,
        "twentieth" => 20,
        "thirtieth" => 30,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Pass 6: project / context prose
// ---------------------------------------------------------------------------

fn pass_project_context(scratch: &mut Scratch, p: &mut ParsedNl) {
    let words = scratch.word_cache.clone();
    let mut i = 0;
    while i < words.len() {
        if !scratch.is_live(words[i].0, words[i].1) {
            i += 1;
            continue;
        }
        let w = scratch.word_lc(words[i]);
        let is_project = matches!(w, "project" | "pro" | "proj");
        let is_context = w == "context" || w == "ctx";
        if !is_project && !is_context {
            i += 1;
            continue;
        }
        // The name is the very next word, and only while no other pass
        // took it: "project today with notes" names no project.
        let name_idx = i + 1;
        if name_idx >= words.len() || !scratch.is_live(words[name_idx].0, words[name_idx].1) {
            i += 1;
            continue;
        }
        let name = scratch.word_orig(words[name_idx]).to_string();
        if !todo::is_valid_tag_name(&name) {
            i += 1;
            continue;
        }
        // Walk back over connector words ("and", "part", "of", "for", "in", "it's", "the").
        const CONNECTORS: &[&str] = &[
            "and", "or", "part", "of", "for", "in", "the", "it's", "its", "a", "an",
        ];
        let mut start_word = i;
        while start_word > 0 {
            let prev_range = words[start_word - 1];
            if !scratch.is_live(prev_range.0, prev_range.1) {
                break;
            }
            let prev = scratch.word_lc(prev_range);
            if CONNECTORS.contains(&prev) {
                start_word -= 1;
            } else {
                break;
            }
        }
        let end_byte = words[name_idx].1;
        scratch.mark(words[start_word].0, end_byte);
        if is_project {
            push_unique(&mut p.projects, &name);
        } else {
            push_unique(&mut p.contexts, &name);
        }
        i = name_idx + 1;
    }
}

// ---------------------------------------------------------------------------
// Pass 7: priority words
// ---------------------------------------------------------------------------

fn pass_priority(scratch: &mut Scratch, p: &mut ParsedNl, priorities: &[char]) {
    if p.priority.is_some() {
        return;
    }
    let words = scratch.word_cache.clone();
    for i in 0..words.len() {
        if !scratch.is_live(words[i].0, words[i].1) {
            continue;
        }
        let w = scratch.word_lc(words[i]);
        let prio = match w {
            "high" | "highest" if next_lc(scratch, &words, i + 1) == Some("priority") => {
                Some(('A', 2))
            }
            "medium" | "med" if next_lc(scratch, &words, i + 1) == Some("priority") => {
                Some(('B', 2))
            }
            "low" if next_lc(scratch, &words, i + 1) == Some("priority") => Some(('C', 2)),
            "priority" | "pri" | "prio" => match next_lc(scratch, &words, i + 1) {
                Some("high" | "highest") if w == "priority" => Some(('A', 2)),
                Some("medium" | "med") if w == "priority" => Some(('B', 2)),
                Some("low") if w == "priority" => Some(('C', 2)),
                // a configured priority letter, either case ("priority e")
                Some(word) => {
                    let mut chars = word.chars();
                    match (chars.next(), chars.next()) {
                        (Some(c), None) => {
                            let upper = c.to_ascii_uppercase();
                            priorities.contains(&upper).then_some((upper, 2))
                        }
                        _ => None,
                    }
                }
                None => None,
            },
            _ => None,
        };
        if let Some((c, count)) = prio {
            scratch.mark(words[i].0, words[i + count - 1].1);
            p.priority = Some(c);
            return;
        }
    }
}

fn next_lc<'a>(scratch: &'a Scratch, words: &[(usize, usize)], i: usize) -> Option<&'a str> {
    words.get(i).map(|r| scratch.word_lc(*r))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn detection_skips_already_tokenized() {
        assert!(!looks_like_natural_language(
            "Buy milk due:2026-05-10",
            d("2026-05-11")
        ));
        assert!(!looks_like_natural_language(
            "Task rec:+1w",
            d("2026-05-11")
        ));
        assert!(!looks_like_natural_language(
            "Hidden t:-3d",
            d("2026-05-11")
        ));
    }

    #[test]
    fn detection_skips_plain_words() {
        assert!(!looks_like_natural_language("Buy milk", d("2026-05-11")));
        assert!(!looks_like_natural_language(
            "(A) Buy milk",
            d("2026-05-11")
        ));
        assert!(!looks_like_natural_language(
            "Buy milk +groceries @store",
            d("2026-05-11")
        ));
    }

    #[test]
    fn detection_fires_on_triggers() {
        assert!(looks_like_natural_language(
            "Buy milk tomorrow",
            d("2026-05-11")
        ));
        assert!(looks_like_natural_language(
            "Pay rent monthly",
            d("2026-05-11")
        ));
        assert!(looks_like_natural_language(
            "Submit timesheet every friday",
            d("2026-05-11")
        ));
        assert!(looks_like_natural_language(
            "Meeting in 3 days",
            d("2026-05-11")
        ));
        assert!(looks_like_natural_language(
            "Call mom on tuesday",
            d("2026-05-11")
        ));
    }

    #[test]
    fn detection_fires_on_day_of_month_phrases() {
        // No single word here is a trigger, but the parser resolves each
        // phrase to a date. The add prompt only parses what detection lets
        // through, so these were saved verbatim with no due date.
        let today = d("2026-05-11");
        let cases = [
            ("Rent on the first of the month", "Rent due:2026-06-01"),
            ("Rent on the 15th of next month", "Rent due:2026-06-15"),
            ("Report first of next month", "Report due:2026-06-01"),
        ];
        for (input, want) in cases {
            assert!(
                looks_like_natural_language(input, d("2026-05-11")),
                "{input}"
            );
            let parsed = try_parse(input, today).unwrap();
            assert_eq!(format_as_todo_txt(&parsed), want, "{input}");
        }
        // "of the month" without a day before it is not a date. Detection
        // must stay off, or `the <N>` elsewhere in the text becomes one.
        for input in [
            "Review end of the month numbers",
            "Announce the 3 winners of employee of the month",
            "Read the second chapter of book of the month",
        ] {
            assert!(
                !looks_like_natural_language(input, d("2026-05-11")),
                "{input}"
            );
        }
    }

    #[test]
    fn day_of_month_parses_what_detection_fires_on() {
        let today = d("2026-05-11");
        let cases = [
            // A bare cardinal after "the" is not a date by itself.
            (
                "Review the 2 drafts, 10th of the month deadline",
                "Review the 2 drafts, deadline due:2026-06-10",
            ),
            ("Rent 15th of the month", "Rent due:2026-05-15"),
            ("Rent 5 of next month", "Rent due:2026-06-05"),
            ("Rent the 15 of the month", "Rent due:2026-05-15"),
        ];
        for (input, want) in cases {
            assert!(
                looks_like_natural_language(input, d("2026-05-11")),
                "{input}"
            );
            let parsed = try_parse(input, today).unwrap();
            assert_eq!(format_as_todo_txt(&parsed), want, "{input}");
        }
        // "the <cardinal>" with no month tail stays text.
        let parsed = try_parse("Read the 2 drafts tomorrow", today).unwrap();
        assert_eq!(
            format_as_todo_txt(&parsed),
            "Read the 2 drafts due:2026-05-12"
        );
    }

    #[test]
    fn the_ordinal_of_a_named_month_uses_that_month() {
        let today = d("2026-05-11");
        for input in [
            "Party the 15th of June",
            "Party on the 15th of June",
            "Party by the 15th of June",
            "Party the 15th June",
        ] {
            let parsed = try_parse(input, today).unwrap();
            assert_eq!(
                format_as_todo_txt(&parsed),
                "Party due:2026-06-15",
                "{input}"
            );
        }
        let parsed = try_parse("Party the 15th of June 2027", today).unwrap();
        assert_eq!(format_as_todo_txt(&parsed), "Party due:2027-06-15");
    }

    #[test]
    fn parses_user_example() {
        let today = d("2026-05-11");
        let input = "Pay rent monthly on the first of the month, show the todo 3 days before the due date. It's part of project home and context bank";
        let parsed = try_parse(input, today).unwrap();
        assert_eq!(parsed.body, "Pay rent");
        assert_eq!(parsed.due, Some(d("2026-06-01")));
        assert_eq!(parsed.rec.as_deref(), Some("+1m"));
        assert_eq!(parsed.threshold.as_deref(), Some("-3d"));
        assert_eq!(parsed.projects, vec!["home".to_string()]);
        assert_eq!(parsed.contexts, vec!["bank".to_string()]);
        assert_eq!(parsed.priority, None);
    }

    #[test]
    fn formats_user_example_canonically() {
        let today = d("2026-05-11");
        let input = "Pay rent monthly on the first of the month, show the todo 3 days before the due date. It's part of project home and context bank";
        let parsed = try_parse(input, today).unwrap();
        let out = format_as_todo_txt(&parsed);
        assert_eq!(out, "Pay rent +home @bank due:2026-06-01 rec:+1m t:-3d");
    }

    #[test]
    fn cyrillic_body_with_parenthetical_does_not_panic() {
        // Regression: a word like "дня)" is 7 bytes (three 2-byte Cyrillic
        // chars + ")"). parse_day_ordinal sliced at byte len-2, landing inside
        // the multibyte 'я' and panicking. The whole app crashed on save.
        let today = d("2026-05-17");
        let parsed = try_parse("Приготовить ужин (на 2 дня) today", today).unwrap();
        assert_eq!(parsed.due, Some(today));
        assert_eq!(parsed.body, "Приготовить ужин (на 2 дня)");
    }

    #[test]
    fn parses_times_of_day_into_due_time() {
        let today = d("2026-05-11");
        let cases = [
            ("Call mom at 3pm", "Call mom due:2026-05-11T15:00"),
            ("Call mom at 15:30", "Call mom due:2026-05-11T15:30"),
            ("Standup tomorrow at 9am", "Standup due:2026-05-12T09:00"),
            ("Standup at 9:45am tomorrow", "Standup due:2026-05-12T09:45"),
            ("Dinner friday at 7 pm", "Dinner due:2026-05-15T19:00"),
            ("Midnight run at 12am", "Midnight run due:2026-05-11T00:00"),
            ("Lunch 12pm", "Lunch due:2026-05-11T12:00"),
        ];
        for (input, want) in cases {
            assert!(
                looks_like_natural_language(input, d("2026-05-11")),
                "{input}"
            );
            let parsed = try_parse(input, today).unwrap();
            assert_eq!(format_as_todo_txt(&parsed), want, "{input}");
        }
        let parsed = try_parse("Gym every day at 06:30", today).unwrap();
        assert_eq!(parsed.due_time, NaiveTime::from_hms_opt(6, 30, 0));
        assert_eq!(parsed.rec.as_deref(), Some("+1d"));
    }

    #[test]
    fn ignores_non_times() {
        let today = d("2026-05-11");
        // A bare 24h time needs `at`; out-of-range clocks never match.
        assert!(!looks_like_natural_language(
            "Score was 15:30",
            d("2026-05-11")
        ));
        assert!(!looks_like_natural_language(
            "Look at 13pm",
            d("2026-05-11")
        ));
        assert!(!looks_like_natural_language("Look at 9:5", d("2026-05-11")));
        let parsed = try_parse("Look at the report tomorrow", today).unwrap();
        assert_eq!(parsed.due_time, None);
        assert_eq!(parsed.body, "Look at the report");
    }

    #[test]
    fn parses_buy_milk_tomorrow() {
        let today = d("2026-05-11");
        let parsed = try_parse("Buy milk tomorrow", today).unwrap();
        assert_eq!(parsed.body, "Buy milk");
        assert_eq!(parsed.due, Some(d("2026-05-12")));
        assert_eq!(parsed.rec, None);
        assert_eq!(parsed.threshold, None);
    }

    #[test]
    fn parses_call_mom_every_week_starting_friday() {
        let today = d("2026-05-11"); // Monday
        let parsed = try_parse(
            "Call mom every week starting Friday for project family",
            today,
        )
        .unwrap();
        assert_eq!(parsed.body, "Call mom");
        assert_eq!(parsed.rec.as_deref(), Some("+1w"));
        assert_eq!(parsed.due, Some(d("2026-05-15"))); // next Friday
        assert_eq!(parsed.projects, vec!["family".to_string()]);
    }

    #[test]
    fn parses_annual_review_due_april_15() {
        let today = d("2026-05-11");
        let parsed = try_parse("Annual review due April 15 +work @office", today).unwrap();
        // "Annual" stays in body: we only treat "annually" as a recurrence
        // trigger ("Annual review" reads as an adjective). "due" is consumed
        // as the date marker so it doesn't survive into the body.
        assert_eq!(parsed.body, "Annual review");
        assert_eq!(parsed.due, Some(d("2027-04-15"))); // April 15 already past this year
        assert_eq!(parsed.projects, vec!["work".to_string()]);
        assert_eq!(parsed.contexts, vec!["office".to_string()]);
        assert_eq!(parsed.rec, None);
    }

    #[test]
    fn date_marker_words_are_consumed() {
        // "due", "by", "on", "starting", "before" preceding a date are
        // consumed alongside the date phrase — none survive in the body.
        let today = d("2026-05-11");
        for input in [
            "Pay rent due Friday",
            "Pay rent by Friday",
            "Pay rent on Friday",
            "Pay rent before Friday",
            "Pay rent starting Friday",
        ] {
            let parsed =
                try_parse(input, today).unwrap_or_else(|| panic!("no parse for {input:?}"));
            assert_eq!(parsed.body, "Pay rent", "input: {input:?}");
            assert!(parsed.due.is_some(), "input: {input:?}");
        }
    }

    #[test]
    fn dangling_before_with_no_date_extracts_nothing() {
        // "before" alone (no following date) is a trigger but yields no
        // extraction — caller falls through and saves as plain prose.
        let today = d("2026-05-11");
        assert!(try_parse("Pay rent before payday", today).is_none());
    }

    #[test]
    fn parses_every_other_friday_show_one_day_before() {
        let today = d("2026-05-11");
        let parsed = try_parse(
            "Submit timesheet every other friday show 1 day before",
            today,
        )
        .unwrap();
        assert_eq!(parsed.body, "Submit timesheet");
        assert_eq!(parsed.rec.as_deref(), Some("+2w"));
        assert_eq!(parsed.threshold.as_deref(), Some("-1d"));
        assert_eq!(parsed.due, Some(d("2026-05-15")));
    }

    #[test]
    fn idempotent_on_canonical_form() {
        let today = d("2026-05-11");
        let parsed = try_parse(
            "Pay rent monthly on the first, show 3 days before due, project home",
            today,
        )
        .unwrap();
        let canonical = format_as_todo_txt(&parsed);
        // Detection should refuse to re-parse the canonical form.
        assert!(!looks_like_natural_language(&canonical, d("2026-05-11")));
    }

    #[test]
    fn first_of_the_month_rolls_forward() {
        let today = d("2026-05-11");
        let parsed = try_parse("Pay rent on the first of the month", today).unwrap();
        assert_eq!(parsed.due, Some(d("2026-06-01")));
    }

    #[test]
    fn nth_skips_current_month_without_that_day() {
        // April has no 31st: the next one is May 31, not today.
        let parsed = try_parse("Pay rent on the 31st", d("2026-04-10")).unwrap();
        assert_eq!(parsed.due, Some(d("2026-05-31")));
    }

    #[test]
    fn nth_29th_skips_non_leap_february() {
        let parsed = try_parse("Pay rent on the 29th", d("2026-02-10")).unwrap();
        assert_eq!(parsed.due, Some(d("2026-03-29")));
    }

    #[test]
    fn nth_past_this_month_skips_next_month_without_that_day() {
        // Jan 30 has passed and February has no 30th.
        let parsed = try_parse("Pay rent on the 30th", d("2026-01-31")).unwrap();
        assert_eq!(parsed.due, Some(d("2026-03-30")));
    }

    #[test]
    fn nth_29th_in_leap_february() {
        let parsed = try_parse("Pay rent on the 29th", d("2028-02-10")).unwrap();
        assert_eq!(parsed.due, Some(d("2028-02-29")));
    }

    #[test]
    fn nth_of_next_month_clamps_to_its_last_day() {
        // April (next month) has no 31st: stay in April.
        let parsed = try_parse("Pay rent on the 31st of next month", d("2026-03-10")).unwrap();
        assert_eq!(parsed.due, Some(d("2026-04-30")));
        // Non-leap February clamps to the 28th.
        let parsed = try_parse("Pay rent on the 30th of next month", d("2026-01-31")).unwrap();
        assert_eq!(parsed.due, Some(d("2026-02-28")));
        // A day the month has is kept as is.
        let parsed = try_parse("Pay rent on the 15th of next month", d("2026-03-10")).unwrap();
        assert_eq!(parsed.due, Some(d("2026-04-15")));
    }

    #[test]
    fn every_monday_on_a_monday_picks_next_week() {
        let today = d("2026-05-11"); // Monday
        let parsed = try_parse("Standup every monday", today).unwrap();
        assert_eq!(parsed.rec.as_deref(), Some("+1w"));
        assert_eq!(parsed.due, Some(d("2026-05-18")));
    }

    #[test]
    fn daily_standup_has_rec_no_due() {
        let today = d("2026-05-11");
        let parsed = try_parse("daily standup", today).unwrap();
        assert_eq!(parsed.body, "standup");
        assert_eq!(parsed.rec.as_deref(), Some("+1d"));
        assert_eq!(parsed.due, None);
    }

    #[test]
    fn business_day_recurrence() {
        let today = d("2026-05-11");
        let parsed = try_parse("Standup every business day", today).unwrap();
        assert_eq!(parsed.rec.as_deref(), Some("+1b"));
        assert_eq!(parsed.body, "Standup");
    }

    #[test]
    fn empty_body_falls_back_to_todo() {
        let today = d("2026-05-11");
        let parsed = try_parse("every monday", today).unwrap();
        let out = format_as_todo_txt(&parsed);
        assert!(out.starts_with("todo "));
        assert!(out.contains("rec:+1w"));
    }

    #[test]
    fn multiple_projects_collected() {
        let today = d("2026-05-11");
        let parsed = try_parse(
            "Plan offsite tomorrow for project home and project rentals",
            today,
        )
        .unwrap();
        assert_eq!(
            parsed.projects,
            vec!["home".to_string(), "rentals".to_string()]
        );
    }

    #[test]
    fn project_shorthand_matches_the_full_keyword() {
        let today = d("2026-05-11");
        for keyword in ["project", "proj", "pro", "PRO"] {
            let input = format!("Fix the printer {keyword} office");
            let parsed = try_parse(&input, today).unwrap();
            assert_eq!(format_as_todo_txt(&parsed), "Fix the printer +office");
        }

        let parsed = try_parse("Fix the printer pri a pro office", today).unwrap();
        assert_eq!(format_as_todo_txt(&parsed), "(A) Fix the printer +office");
    }

    #[test]
    fn invalid_project_name_left_in_body() {
        // "project two words" has "two" as the candidate name. Valid tag name
        // (no spaces in "two"), so we'd actually consume "project two" — the
        // bare word "words" remains. This is the documented behavior.
        let today = d("2026-05-11");
        let parsed = try_parse("Refactor tomorrow project two words", today).unwrap();
        assert_eq!(parsed.projects, vec!["two".to_string()]);
        assert!(parsed.body.contains("words"));
    }

    #[test]
    fn sigiled_tokens_collected() {
        let today = d("2026-05-11");
        let parsed = try_parse("Buy milk tomorrow +groceries @store", today).unwrap();
        assert_eq!(parsed.projects, vec!["groceries".to_string()]);
        assert_eq!(parsed.contexts, vec!["store".to_string()]);
        assert_eq!(parsed.body, "Buy milk");
    }

    #[test]
    fn priority_high_priority_maps_to_a() {
        let today = d("2026-05-11");
        let parsed = try_parse("Fix bug high priority tomorrow", today).unwrap();
        assert_eq!(parsed.priority, Some('A'));
        assert_eq!(parsed.due, Some(d("2026-05-12")));
        assert_eq!(parsed.body, "Fix bug");
    }

    #[test]
    fn priority_letter_uses_the_configured_ring() {
        // With priorities = A..E configured, "priority e" and "priority E"
        // both set (E), like picking E with the p key. A letter outside the
        // ring is not a priority, and the word phrases keep working.
        let today = d("2026-05-11");
        let ring = ['A', 'B', 'C', 'D', 'E'];
        for input in ["Fix the printer priority e", "Fix the printer priority E"] {
            let parsed = try_parse_with_priorities(input, today, &ring).unwrap();
            assert_eq!(parsed.priority, Some('E'), "{input}");
            assert_eq!(format_as_todo_txt(&parsed), "(E) Fix the printer");
        }
        assert!(try_parse_with_priorities("Fix the printer priority z", today, &ring).is_none());
        let parsed = try_parse_with_priorities("Fix bug high priority", today, &ring).unwrap();
        assert_eq!(parsed.priority, Some('A'));
        // the default ring still only knows A..C
        assert!(try_parse("Fix the printer priority e", today).is_none());
    }

    #[test]
    fn priority_shorthand_uses_the_configured_ring() {
        let today = d("2026-05-11");
        for input in ["Fix the printer pri a", "Fix the printer PRIO A"] {
            let parsed = try_parse(input, today).unwrap();
            assert_eq!(format_as_todo_txt(&parsed), "(A) Fix the printer");
        }

        let input = "Fix the printer prio e";
        let parsed = try_parse_with_priorities(input, today, &['A', 'E']).unwrap();
        assert_eq!(format_as_todo_txt(&parsed), "(E) Fix the printer");
        assert!(try_parse(input, today).is_none());

        let parsed = try_parse("Review PR A tomorrow", today).unwrap();
        assert_eq!(parsed.priority, None);
        assert_eq!(parsed.body, "Review PR A");
    }

    #[test]
    fn leading_priority_prefix_is_recognized() {
        // "(A) " at the head of the buffer sets priority and is stripped from
        // the body. Without this pass, the body would carry the prefix and
        // format_as_todo_txt would emit "(A) (A) Buy milk ..." if the prose
        // also mentioned priority.
        let today = d("2026-05-11");
        let parsed = try_parse("(A) Buy milk tomorrow", today).unwrap();
        assert_eq!(parsed.priority, Some('A'));
        assert_eq!(parsed.body, "Buy milk");
        assert_eq!(parsed.due, Some(d("2026-05-12")));
        assert_eq!(format_as_todo_txt(&parsed), "(A) Buy milk due:2026-05-12");
    }

    #[test]
    fn leading_priority_does_not_double_up_with_prose() {
        // If both the prefix and a prose priority phrase are present, the
        // prefix wins and the prose pass is short-circuited so the output
        // doesn't carry two "(X) " heads.
        let today = d("2026-05-11");
        let parsed = try_parse("(B) Fix bug high priority tomorrow", today).unwrap();
        assert_eq!(parsed.priority, Some('B'));
        let out = format_as_todo_txt(&parsed);
        assert_eq!(out.matches("(B)").count(), 1);
        assert!(!out.contains("(A)"));
    }

    #[test]
    fn try_parse_returns_none_when_nothing_extracted() {
        let today = d("2026-05-11");
        // No triggers, no extraction — try_parse returns None and the caller
        // falls through to the plain save path.
        assert!(try_parse("Hello world", today).is_none());
        // Trigger fires ("every") but the recurrence phrase is unrecognizable,
        // and no other pass finds anything — extraction is still empty.
        assert!(try_parse("every gnarbax", today).is_none());
    }

    #[test]
    fn rec_values_are_recurrence_module_compatible() {
        // Cross-check: every emitted rec: value must round-trip through the
        // recurrence parser the rest of the app uses. Catches drift if either
        // parser's grammar changes.
        let today = d("2026-05-11");
        for input in [
            "every day standup",
            "weekly review",
            "every monday meeting",
            "every 3 weeks haircut",
            "every other friday",
            "every business day check inbox",
            "yearly taxes",
            "biweekly retro",
        ] {
            let parsed =
                try_parse(input, today).unwrap_or_else(|| panic!("no parse for {input:?}"));
            let rec = parsed.rec.unwrap_or_else(|| panic!("no rec for {input:?}"));
            assert!(
                crate::recurrence::parse_rec_spec(&rec).is_some(),
                "rec value {rec:?} from {input:?} failed recurrence::parse_rec_spec"
            );
        }
    }

    #[test]
    fn threshold_values_are_threshold_module_compatible() {
        let today = d("2026-05-11");
        for input in [
            "Task due tomorrow show 3 days before due",
            "Task due tomorrow 2 weeks before due",
            "Task due tomorrow show 1 month before",
        ] {
            let parsed =
                try_parse(input, today).unwrap_or_else(|| panic!("no parse for {input:?}"));
            let t = parsed
                .threshold
                .unwrap_or_else(|| panic!("no threshold for {input:?}"));
            assert!(
                crate::threshold::parse_threshold(&t).is_some(),
                "t value {t:?} from {input:?} failed threshold::parse_threshold"
            );
        }
    }

    /// Parse with `today` = Thursday 2026-12-10 and format the result.
    fn canon(input: &str) -> Option<String> {
        try_parse(input, d("2026-12-10")).map(|p| format_as_todo_txt(&p))
    }

    #[test]
    fn the_ordinal_mid_phrase_is_not_a_date() {
        assert_eq!(
            canon("Finish the first draft by Friday").as_deref(),
            Some("Finish the first draft due:2026-12-11")
        );
        assert_eq!(
            canon("Work on the second draft tomorrow").as_deref(),
            Some("Work on the second draft due:2026-12-11")
        );
        assert_eq!(
            canon("Read the 3rd chapter tomorrow").as_deref(),
            Some("Read the 3rd chapter due:2026-12-11")
        );
        // An ordinal that ends the phrase is still a date.
        assert_eq!(
            canon("Pay rent on the first").as_deref(),
            Some("Pay rent due:2027-01-01")
        );
        assert_eq!(
            canon("Pay rent on the 15th, then relax").as_deref(),
            Some("Pay rent then relax due:2026-12-15")
        );
        assert_eq!(
            canon("Pay rent on the 15th at 9am").as_deref(),
            Some("Pay rent due:2026-12-15T09:00")
        );
    }

    #[test]
    fn ambiguous_weekday_and_month_words_need_a_marker_or_phrase_end() {
        assert_eq!(
            canon("Buy sun cream tomorrow").as_deref(),
            Some("Buy sun cream due:2026-12-11")
        );
        assert_eq!(canon("Buy sun cream"), None);
        assert_eq!(canon("Fix the chair I sat on"), None);
        assert_eq!(canon("Mon ami called"), None);
        assert_eq!(
            canon("Order paint, 2 may not be enough tomorrow").as_deref(),
            Some("Order paint, 2 may not be enough due:2026-12-11")
        );
        assert_eq!(
            canon("Kids may 3 cookies tomorrow").as_deref(),
            Some("Kids may 3 cookies due:2026-12-11")
        );
        // After a marker, at the end, or before a comma they are dates.
        assert_eq!(
            canon("Picnic on sun").as_deref(),
            Some("Picnic due:2026-12-13")
        );
        assert_eq!(
            canon("Picnic sat").as_deref(),
            Some("Picnic due:2026-12-12")
        );
        assert_eq!(
            canon("Call mom wed, bring cake").as_deref(),
            Some("Call mom bring cake due:2026-12-16")
        );
        assert_eq!(
            canon("Hold mail until mon").as_deref(),
            Some("Hold mail due:2026-12-14")
        );
        assert_eq!(
            canon("Pay rent may 5").as_deref(),
            Some("Pay rent due:2027-05-05")
        );
        assert_eq!(
            canon("Party by may 2nd with cake").as_deref(),
            Some("Party with cake due:2027-05-02")
        );
        assert_eq!(
            canon("Party 2 may").as_deref(),
            Some("Party due:2027-05-02")
        );
        // Full weekday names and unambiguous abbreviations stay bare dates.
        assert_eq!(
            canon("Hike sunday with Sam").as_deref(),
            Some("Hike with Sam due:2026-12-13")
        );
        assert_eq!(
            canon("Gym fri with Sam").as_deref(),
            Some("Gym with Sam due:2026-12-11")
        );
    }

    #[test]
    fn invalid_sigil_tokens_stay_in_body() {
        assert_eq!(
            canon("Lunch @ noon tomorrow").as_deref(),
            Some("Lunch @ noon due:2026-12-11")
        );
        assert_eq!(
            canon("Buy milk + eggs tomorrow").as_deref(),
            Some("Buy milk + eggs due:2026-12-11")
        );
        assert_eq!(
            canon("Call @10:30 tomorrow +home").as_deref(),
            Some("Call @10:30 +home due:2026-12-11")
        );
    }

    #[test]
    fn project_keyword_only_names_the_next_live_word() {
        assert_eq!(
            canon("Update project today with notes").as_deref(),
            Some("Update project with notes due:2026-12-10")
        );
        let parsed = try_parse(
            "Fix bug for project +work tomorrow morning",
            d("2026-12-10"),
        )
        .unwrap();
        assert_eq!(parsed.projects, vec!["work".to_string()]);
        assert!(parsed.body.contains("morning"), "{}", parsed.body);
    }

    #[test]
    fn leading_creation_date_is_not_the_due_date() {
        assert_eq!(
            canon("2026-05-01 Buy milk tomorrow").as_deref(),
            Some("2026-05-01 Buy milk due:2026-12-11")
        );
        let parsed = try_parse("(A) 2026-05-01 Call mom tomorrow", d("2026-12-10")).unwrap();
        assert_eq!(parsed.created, Some(d("2026-05-01")));
        assert_eq!(parsed.due, Some(d("2026-12-11")));
        assert_eq!(
            format_as_todo_txt(&parsed),
            "(A) 2026-05-01 Call mom due:2026-12-11"
        );
        // A date later in the line is still the due date.
        assert_eq!(
            canon("Dentist 2027-01-05").as_deref(),
            Some("Dentist due:2027-01-05")
        );
    }

    /// Parse with `today` = Friday 2026-12-11 and format the result.
    fn canon_fri(input: &str) -> Option<String> {
        try_parse(input, d("2026-12-11")).map(|p| format_as_todo_txt(&p))
    }

    #[test]
    fn future_leading_date_is_the_due_date() {
        let parsed = try_parse("2026-12-24 Christmas party at 7pm", d("2026-12-11")).unwrap();
        assert_eq!(parsed.created, None);
        assert_eq!(
            format_as_todo_txt(&parsed),
            "Christmas party due:2026-12-24T19:00"
        );
        assert_eq!(
            canon_fri("2027-01-15 Pay taxes show 3 days before due").as_deref(),
            Some("Pay taxes due:2027-01-15 t:-3d")
        );
        let parsed = try_parse("(A) 2026-05-01 Call mom tomorrow", d("2026-12-11")).unwrap();
        assert_eq!(parsed.created, Some(d("2026-05-01")));
        assert_eq!(parsed.due, Some(d("2026-12-12")));
        // Today's date is still a creation date.
        let parsed = try_parse("2026-12-11 Call mom tomorrow", d("2026-12-11")).unwrap();
        assert_eq!(parsed.created, Some(d("2026-12-11")));
        assert_eq!(parsed.due, Some(d("2026-12-12")));
    }

    #[test]
    fn the_ordinal_after_a_due_marker_is_a_date_mid_phrase() {
        assert_eq!(
            canon_fri("Submit taxes by the 15th with receipts").as_deref(),
            Some("Submit taxes with receipts due:2026-12-15")
        );
        assert_eq!(
            canon_fri("Finish report by the 3rd for Bob").as_deref(),
            Some("Finish report for Bob due:2027-01-03")
        );
        assert_eq!(
            canon_fri("Pay rent on the 1st of every month").as_deref(),
            Some("Pay rent due:2027-01-01 rec:+1m")
        );
        assert_eq!(
            canon_fri("Rent due the 1st of each month").as_deref(),
            Some("Rent due:2027-01-01 rec:+1m")
        );
        // `on` is not a due marker: the ordinal still has to end the phrase.
        assert_eq!(
            canon_fri("Work on the second draft tomorrow").as_deref(),
            Some("Work on the second draft due:2026-12-12")
        );
    }

    #[test]
    fn markers_consume_words_skipped_over_an_extracted_time() {
        assert_eq!(
            canon_fri("Stay late until 5pm tomorrow").as_deref(),
            Some("Stay late due:2026-12-12T17:00")
        );
        assert_eq!(
            canon_fri("Work until 5pm on friday").as_deref(),
            Some("Work due:2026-12-11T17:00")
        );
        assert_eq!(
            canon_fri("Work on 5pm friday").as_deref(),
            Some("Work due:2026-12-11T17:00")
        );
    }

    #[test]
    fn ambiguous_words_before_a_clause_or_capitalised_are_dates() {
        assert_eq!(
            canon_fri("Lunch wed with Sam").as_deref(),
            Some("Lunch with Sam due:2026-12-16")
        );
        assert_eq!(
            canon_fri("Meeting mon at 9").as_deref(),
            Some("Meeting at 9 due:2026-12-14")
        );
        assert_eq!(
            canon_fri("Call mom sun at noon").as_deref(),
            Some("Call mom at noon due:2026-12-13")
        );
        assert_eq!(
            canon_fri("May 15 dentist appointment").as_deref(),
            Some("dentist appointment due:2027-05-15")
        );
        assert_eq!(
            canon_fri("Dentist Wed afternoon").as_deref(),
            Some("Dentist afternoon due:2026-12-16")
        );
        // A run of weekdays: the first one wins.
        assert_eq!(
            canon_fri("gym mon wed fri").as_deref(),
            Some("gym wed fri due:2026-12-14")
        );
        assert_eq!(canon_fri("Buy sun cream"), None);
        assert_eq!(canon_fri("Fix the chair I sat on"), None);
        assert_eq!(canon_fri("Order paint, 2 may not be enough"), None);
        assert_eq!(canon_fri("Mon ami called"), None);
        assert_eq!(canon_fri("May the force be with you"), None);
    }

    #[test]
    fn feb_29_resolves_to_the_next_leap_day() {
        // Past this leap year's Feb 29: skip to 2032, not 2028-02-29.
        let parsed = try_parse("Renew feb 29", d("2028-03-05")).unwrap();
        assert_eq!(parsed.due, Some(d("2032-02-29")));
        let parsed = try_parse("Renew 29th of February", d("2028-03-05")).unwrap();
        assert_eq!(parsed.due, Some(d("2032-02-29")));
        // Non-leap year: the next Feb 29 is recognised.
        let parsed = try_parse("Renew feb 29", d("2026-12-10")).unwrap();
        assert_eq!(parsed.due, Some(d("2028-02-29")));
        assert_eq!(parsed.body, "Renew");
        // Still upcoming this leap year: keep it.
        let parsed = try_parse("Renew feb 29", d("2028-01-05")).unwrap();
        assert_eq!(parsed.due, Some(d("2028-02-29")));
    }

    #[test]
    fn the_ordinal_after_a_due_marker_needs_a_clause_mid_phrase() {
        assert_eq!(canon_fri("Plant bulbs before the first frost"), None);
        assert_eq!(
            canon_fri("Finish slides before the first meeting tomorrow").as_deref(),
            Some("Finish slides before the first meeting due:2026-12-12")
        );
        assert_eq!(
            canon_fri("due the first thing tomorrow").as_deref(),
            Some("due the first thing due:2026-12-12")
        );
        assert_eq!(canon_fri("Read by the 2nd chapter"), None);
        // A bare number after a due marker at the end of the phrase.
        assert_eq!(
            canon_fri("Pay by the 5").as_deref(),
            Some("Pay due:2027-01-05")
        );
    }

    #[test]
    fn ambiguous_words_yield_to_determiners_verbs_and_other_dates() {
        let cases = [
            ("We sat with Bob tomorrow", "We sat with Bob due:2026-12-12"),
            ("Buy Sun cream tomorrow", "Buy Sun cream due:2026-12-12"),
            (
                "Ask the Sat tutor tomorrow",
                "Ask the Sat tutor due:2026-12-12",
            ),
            (
                "Pick up kids at the Sun center at 3pm",
                "Pick up kids at the Sun center due:2026-12-11T15:00",
            ),
            ("Call mom sun at noon", "Call mom at noon due:2026-12-13"),
            (
                "Brunch Sat at 10 with Sam",
                "Brunch at 10 with Sam due:2026-12-12",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(canon_fri(input).as_deref(), Some(want), "{input}");
        }
        for input in [
            "Sat at the bar",
            "Sat with the kids all day",
            "Move pots into the sun for my plants",
            "wed at the church",
            "In May we travel",
            "Call May for lunch",
        ] {
            assert_eq!(canon_fri(input), None, "{input}");
        }
    }

    /// The full save pipeline `tuxedo add`, the inbox and the capture server
    /// run, with today = Friday 2026-12-11.
    fn add_line(input: &str) -> String {
        crate::inbox::canonicalize_line(input, d("2026-12-11"))
            .unwrap()
            .raw
    }

    #[test]
    fn detection_lets_through_every_phrase_the_parser_reads() {
        let cases = [
            ("Pay rent on the 15th", "2026-12-11 Pay rent due:2026-12-15"),
            ("Wait until the 31st", "2026-12-11 Wait due:2026-12-31"),
            (
                "Hold mail until the 20th",
                "2026-12-11 Hold mail due:2026-12-20",
            ),
            (
                "2026-12-24 Christmas party",
                "2026-12-11 Christmas party due:2026-12-24",
            ),
            (
                "(A) 2026-12-24 Christmas party",
                "(A) 2026-12-11 Christmas party due:2026-12-24",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(add_line(input), want, "{input}");
        }
        // A leading date up to today is a creation date: no rewrite at all.
        let today = d("2026-12-11");
        for input in [
            "2026-05-01 already dated +home",
            "2026-12-11 Call mom",
            "Work on the 2 drafts",
        ] {
            assert!(!looks_like_natural_language(input, today), "{input}");
        }
        assert_eq!(
            add_line("2026-05-01 Buy +home milk"),
            "2026-05-01 Buy +home milk"
        );
    }

    #[test]
    fn done_lines_keep_their_dates() {
        let today = d("2026-12-11");
        for input in [
            "x 2026-12-01 2026-11-01 foo tomorrow",
            "x 2026-12-01 foo tomorrow",
            "x\t2026-12-01 2026-12-24 foo",
        ] {
            assert!(!looks_like_natural_language(input, today), "{input}");
        }
        assert_eq!(
            add_line("x 2026-12-01 2026-11-01 foo tomorrow"),
            "x 2026-12-01 2026-11-01 foo tomorrow"
        );
        // A word starting with x is not a done marker.
        assert!(looks_like_natural_language("xray tomorrow", today));
    }

    #[test]
    fn future_leading_date_beats_a_later_date_phrase() {
        assert_eq!(
            canon_fri("(A) 2026-12-24 party tomorrow").as_deref(),
            Some("(A) party tomorrow due:2026-12-24")
        );
        assert_eq!(
            add_line("2026-12-24 party on friday"),
            "2026-12-11 party on friday due:2026-12-24"
        );
    }

    #[test]
    fn stacked_markers_are_bounded() {
        let input = format!("{}tomorrow", "on ".repeat(50_000));
        let parsed = try_parse(&input, d("2026-12-11")).unwrap();
        assert_eq!(parsed.due, Some(d("2026-12-12")));
        // Only the last three markers go with the date.
        assert_eq!(parsed.body.split(' ').count(), 50_000 - 3);
        let input = format!("Hold {}friday", "until ".repeat(20_000));
        assert!(try_parse(&input, d("2026-12-11")).is_some());
        let input = format!("{}tomorrow", "and ".repeat(50_000));
        assert_eq!(try_parse(&input, d("2026-12-11")).unwrap().body, "");
        // A short stack is still one date phrase.
        assert_eq!(
            canon_fri("Pay rent due on the 15th").as_deref(),
            Some("Pay rent due:2026-12-15")
        );
    }

    #[test]
    fn leading_tags_keep_the_first_word_exception() {
        for input in [
            "@shop Sun cream",
            "@home Sat at the bar",
            "@work Mon ami called",
        ] {
            let parsed = try_parse(input, d("2026-12-11"));
            assert_eq!(parsed.and_then(|p| p.due), None, "{input}");
        }
        assert_eq!(add_line("@shop Sun cream"), "2026-12-11 Sun cream @shop");
        assert_eq!(
            add_line("+proj Lunch wed with Sam"),
            "2026-12-11 Lunch with Sam +proj due:2026-12-16"
        );
    }

    #[test]
    fn every_marker_of_a_stack_counts_as_due_marker() {
        assert_eq!(
            add_line("Submit taxes due on the 15th with receipts"),
            "2026-12-11 Submit taxes with receipts due:2026-12-15"
        );
        assert_eq!(
            add_line("Pay due on the 5"),
            "2026-12-11 Pay due:2027-01-05"
        );
        assert_eq!(canon_fri("Work on the first draft"), None);
        assert_eq!(canon_fri("Based on the 2nd edition"), None);
    }

    #[test]
    fn iso_date_after_on_is_the_due_date() {
        assert_eq!(
            add_line("Party on 2027-01-05"),
            "2026-12-11 Party due:2027-01-05"
        );
        assert_eq!(
            add_line("Party by 2027-01-05"),
            "2026-12-11 Party due:2027-01-05"
        );
        assert_eq!(add_line("Party 2027-01-05"), "2026-12-11 Party 2027-01-05");
    }
}
