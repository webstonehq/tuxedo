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
}

/// Cheap heuristic gating the full parse. Returns `true` when the buffer
/// looks like prose worth interpreting. Two rules:
///
/// 1. The buffer must not already contain a `due:` / `rec:` / `t:` token —
///    that means the user (or a previous NL rewrite) already produced
///    canonical form, so leave it alone.
/// 2. The buffer must contain at least one trigger word (date words,
///    weekdays, months, recurrence vocabulary, `before`, `project`,
///    `context`, …).
pub fn looks_like_natural_language(text: &str) -> bool {
    if has_kv_token(text, "due") || has_kv_token(text, "rec") || has_kv_token(text, "t") {
        return false;
    }
    contains_trigger(text)
}

/// Main entry point. `today` resolves relative dates ("tomorrow", "the first
/// of the month"). Returns `None` when the parser couldn't extract anything
/// structured — the caller then falls through to the plain save path.
pub fn try_parse(text: &str, today: NaiveDate) -> Option<ParsedNl> {
    let mut scratch = Scratch::new(text);
    let mut parsed = ParsedNl::default();

    pass_leading_priority(&mut scratch, &mut parsed);
    pass_sigiled(&mut scratch, &mut parsed);
    pass_threshold(&mut scratch, &mut parsed);
    let weekday_hint = pass_recurrence(&mut scratch, &mut parsed);
    pass_time(&mut scratch, &mut parsed);
    pass_date(&mut scratch, &mut parsed, today, weekday_hint);
    if parsed.due_time.is_some() && parsed.due.is_none() {
        parsed.due = Some(today);
    }
    pass_project_context(&mut scratch, &mut parsed);
    pass_priority(&mut scratch, &mut parsed);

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
        "proj",
        "context",
        "ctx",
        "priority",
        "before",
        "starting",
        "due",
        "by",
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
    words.windows(4).any(|w| {
        parse_day_ordinal(w[0]).is_some()
            && w[1] == "of"
            && matches!(w[2], "the" | "next")
            && w[3] == "month"
    })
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
        while tokens.first().is_some_and(|t| is_connector(t)) {
            tokens.remove(0);
        }
        while tokens.last().is_some_and(|t| is_connector(t)) {
            tokens.pop();
        }
        let joined = tokens.join(" ");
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
// Pass 0: leading "(X) " priority prefix
// ---------------------------------------------------------------------------

/// Strip a leading `(X) ` priority token if the user typed canonical priority
/// syntax inside an otherwise prose buffer (e.g. `"(A) Buy milk tomorrow"`).
/// Without this, the `(A)` survives into the body — saving still works because
/// `todo::parse_line` strips it on re-parse, but `format_as_todo_txt` would
/// emit `"(A) Buy milk ..."` with the priority living *in the body*, and any
/// subsequent priority word in the prose would double up the prefix.
fn pass_leading_priority(scratch: &mut Scratch, p: &mut ParsedNl) {
    let bytes = scratch.text.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'('
        && bytes[1].is_ascii_uppercase()
        && bytes[2] == b')'
        && bytes[3] == b' '
    {
        p.priority = Some(bytes[1] as char);
        scratch.mark(0, 4);
    }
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
            push_unique(&mut p.projects, name);
            scratch.mark(s, e);
        } else if let Some(name) = tok.strip_prefix('@') {
            push_unique(&mut p.contexts, name);
            scratch.mark(s, e);
        }
    }
}

fn push_unique(out: &mut Vec<String>, name: &str) {
    if name.is_empty() || !todo::is_valid_tag_name(name) {
        return;
    }
    if !out.iter().any(|x| x == name) {
        out.push(name.to_string());
    }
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

fn pass_date(
    scratch: &mut Scratch,
    p: &mut ParsedNl,
    today: NaiveDate,
    weekday_hint: Option<Weekday>,
) {
    let words = scratch.word_cache.clone();
    for i in 0..words.len() {
        if !scratch.is_live(words[i].0, words[i].1) {
            continue;
        }
        if let Some((date, count)) = match_date_at(scratch, &words, i, today) {
            let start_byte = words[i].0;
            let end_byte = words[i + count - 1].1;
            scratch.mark(start_byte, end_byte);
            p.due = Some(date);
            return;
        }
    }
    if p.due.is_none()
        && let Some(wd) = weekday_hint
        && let Some(d) = next_weekday(today, wd, true)
    {
        p.due = Some(d);
    }
}

/// Try every supported date phrase starting at `words[i]`. Returns the
/// resolved date and the number of words to consume.
fn match_date_at(
    scratch: &Scratch,
    words: &[(usize, usize)],
    i: usize,
    today: NaiveDate,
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

    // Marker words that introduce a date phrase: "due April 15", "on Friday",
    // "by the 15th", "starting Friday", "before December 5". The marker is
    // consumed along with the date so it doesn't survive into the body. Any
    // "before" still standing at this point has already been ignored by the
    // threshold pass (which would have consumed "N <unit> before [trailers]").
    if matches!(w, "starting" | "on" | "due" | "by" | "before")
        && let Some((d, count)) = next_alive_match(scratch, words, i + 1, today)
    {
        return Some((d, 1 + count));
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

    // "MONTH D[ord]?(, YYYY)?"
    if let Some(month) = parse_month(w)
        && i + 1 < words.len()
        && let Some(day) = parse_day_ordinal(scratch.word_lc(words[i + 1]))
    {
        let (year, consumed) = match try_parse_year(scratch, words, i + 2) {
            Some(y) => (y, 3),
            None => (today.year(), 2),
        };
        if let Some(d) = NaiveDate::from_ymd_opt(year, month, day) {
            let rolled = if consumed == 2 && d < today {
                NaiveDate::from_ymd_opt(year + 1, month, day).unwrap_or(d)
            } else {
                d
            };
            return Some((rolled, consumed));
        }
    }

    // "D[ord] (of)? MONTH(, YYYY)?"
    if let Some(found) = match_day_of_month_name(scratch, words, i, today) {
        return Some(found);
    }

    if w == "the"
        && i + 1 < words.len()
        && let Some(day) = parse_day_ordinal(scratch.word_lc(words[i + 1]))
    {
        // "the 15th of June": the named month wins over the bare ordinal.
        if let Some((d, count)) = match_day_of_month_name(scratch, words, i + 1, today) {
            return Some((d, 1 + count));
        }
        // "the (Nth|first|...) (of (the|next) month)?". A bare cardinal
        // needs the month tail: "the 15 of the month" is a date, "the 2
        // drafts" is not.
        let (date, consumed) = resolve_ordinal_month_phrase(scratch, words, i + 2, today, day);
        let cardinal = scratch.word_lc(words[i + 1]).parse::<u32>().is_ok();
        if consumed > 0 || !cardinal {
            return Some((date, 2 + consumed));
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
/// rolls to next year.
fn match_day_of_month_name(
    scratch: &Scratch,
    words: &[(usize, usize)],
    i: usize,
    today: NaiveDate,
) -> Option<(NaiveDate, usize)> {
    let day = parse_day_ordinal(scratch.word_lc(words[i]))?;
    let mut j = i + 1;
    if j < words.len() && scratch.word_lc(words[j]) == "of" {
        j += 1;
    }
    if j >= words.len() {
        return None;
    }
    let month = parse_month(scratch.word_lc(words[j]))?;
    let (year, year_extra) = match try_parse_year(scratch, words, j + 1) {
        Some(y) => (y, 1),
        None => (today.year(), 0),
    };
    let d = NaiveDate::from_ymd_opt(year, month, day)?;
    let rolled = if year_extra == 0 && d < today {
        NaiveDate::from_ymd_opt(year + 1, month, day).unwrap_or(d)
    } else {
        d
    };
    Some((rolled, j - i + 1 + year_extra))
}

/// Recurse into the date matcher at `i`, skipping over any consumed words.
/// Used by the `starting`/`on` wrappers so they can prefix a real date phrase.
fn next_alive_match(
    scratch: &Scratch,
    words: &[(usize, usize)],
    mut i: usize,
    today: NaiveDate,
) -> Option<(NaiveDate, usize)> {
    while i < words.len() && !scratch.is_live(words[i].0, words[i].1) {
        i += 1;
    }
    if i >= words.len() {
        return None;
    }
    match_date_at(scratch, words, i, today)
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
        let is_project = w == "project" || w == "proj";
        let is_context = w == "context" || w == "ctx";
        if !is_project && !is_context {
            i += 1;
            continue;
        }
        // Find the next live word as the name.
        let mut name_idx = i + 1;
        while name_idx < words.len() && !scratch.is_live(words[name_idx].0, words[name_idx].1) {
            name_idx += 1;
        }
        if name_idx >= words.len() {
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

fn pass_priority(scratch: &mut Scratch, p: &mut ParsedNl) {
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
            "priority" => match next_lc(scratch, &words, i + 1) {
                Some("a") => Some(('A', 2)),
                Some("b") => Some(('B', 2)),
                Some("c") => Some(('C', 2)),
                Some("high") | Some("highest") => Some(('A', 2)),
                Some("medium") | Some("med") => Some(('B', 2)),
                Some("low") => Some(('C', 2)),
                _ => None,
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
        assert!(!looks_like_natural_language("Buy milk due:2026-05-10"));
        assert!(!looks_like_natural_language("Task rec:+1w"));
        assert!(!looks_like_natural_language("Hidden t:-3d"));
    }

    #[test]
    fn detection_skips_plain_words() {
        assert!(!looks_like_natural_language("Buy milk"));
        assert!(!looks_like_natural_language("(A) Buy milk"));
        assert!(!looks_like_natural_language("Buy milk +groceries @store"));
    }

    #[test]
    fn detection_fires_on_triggers() {
        assert!(looks_like_natural_language("Buy milk tomorrow"));
        assert!(looks_like_natural_language("Pay rent monthly"));
        assert!(looks_like_natural_language("Submit timesheet every friday"));
        assert!(looks_like_natural_language("Meeting in 3 days"));
        assert!(looks_like_natural_language("Call mom on tuesday"));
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
            assert!(looks_like_natural_language(input), "{input}");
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
            assert!(!looks_like_natural_language(input), "{input}");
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
            assert!(looks_like_natural_language(input), "{input}");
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
            assert!(looks_like_natural_language(input), "{input}");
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
        assert!(!looks_like_natural_language("Score was 15:30"));
        assert!(!looks_like_natural_language("Look at 13pm"));
        assert!(!looks_like_natural_language("Look at 9:5"));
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
        assert!(!looks_like_natural_language(&canonical));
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
}
