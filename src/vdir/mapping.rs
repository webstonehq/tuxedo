//! Field mapping between a todo.txt line and a VTODO.
//!
//! Both sides are reduced to [`Fields`] — the values the two formats share —
//! so a change is detected (and applied) per field. Anything else on the
//! line rides along in `X-TUXEDO-LINE`, and anything else in the `.ics`
//! (alarms, descriptions, client extensions) is left untouched on update.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};

use super::ical::{self, Prop, Span};
use crate::recurrence::{self, RecUnit};
use crate::todo::{self, Task};

const PRODID: &str = "-//webstonehq//tuxedo//EN";
const LINE_PROP: &str = "X-TUXEDO-LINE";

/// A recurrence rule as far as todo.txt can express it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Rule {
    #[default]
    Absent,
    /// `rec:Nu` ⇄ `RRULE:FREQ=..;INTERVAL=N` (`1b` ⇄ weekdays).
    Simple { n: u32, unit: RecUnit },
    /// An RRULE with no `rec:` equivalent (BYMONTHDAY, COUNT, ...).
    Other(String),
}

/// The values a todo.txt line and a VTODO have in common, normalized so
/// that exporting a line and reading it back compares equal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fields {
    /// SUMMARY text: the line's description without priority, dates, and
    /// tags (`body_only`), except tag-like words (URLs, `+p`, `key:value`)
    /// that a remote SUMMARY carries; see [`summary_text`].
    pub summary: String,
    /// iCalendar priority class: 0 none, 1 high (A), 5 medium (B), 9 low (C+).
    pub priority: u8,
    pub due: Option<NaiveDate>,
    /// `HH:MM` of a timed `due:YYYY-MM-DDTHH:MM` ⇄ a DATE-TIME `DUE`.
    pub due_time: Option<String>,
    /// From an absolute `t:` threshold date.
    pub start: Option<NaiveDate>,
    pub done: bool,
    pub completed: Option<NaiveDate>,
    pub created: Option<NaiveDate>,
    /// Sorted, deduplicated: projects bare, contexts with a leading `@`.
    pub categories: Vec<String>,
    pub rule: Rule,
}

/// A mapped field and the iCalendar properties that carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Summary,
    Priority,
    Due,
    Start,
    Status,
    Created,
    Categories,
    Rule,
}

impl Field {
    const ALL: [Field; 8] = [
        Field::Summary,
        Field::Priority,
        Field::Due,
        Field::Start,
        Field::Status,
        Field::Created,
        Field::Categories,
        Field::Rule,
    ];

    fn props(self) -> &'static [&'static str] {
        match self {
            Field::Summary => &["SUMMARY"],
            Field::Priority => &["PRIORITY"],
            Field::Due => &["DUE"],
            Field::Start => &["DTSTART"],
            Field::Status => &["STATUS", "COMPLETED", "PERCENT-COMPLETE"],
            Field::Created => &["CREATED"],
            Field::Categories => &["CATEGORIES"],
            Field::Rule => &["RRULE"],
        }
    }

    fn differs(self, a: &Fields, b: &Fields) -> bool {
        match self {
            Field::Summary => a.summary != b.summary,
            Field::Priority => a.priority != b.priority,
            Field::Due => a.due != b.due || a.due_time != b.due_time,
            // DTSTART must share DUE's value type (DATE vs DATE-TIME), so it
            // is rewritten when the due time comes or goes.
            Field::Start => {
                a.start != b.start
                    || (b.start.is_some() && a.due_time.is_some() != b.due_time.is_some())
            }
            Field::Status => a.done != b.done || a.completed != b.completed,
            Field::Created => a.created != b.created,
            Field::Categories => a.categories != b.categories,
            Field::Rule => a.rule != b.rule,
        }
    }
}

/// Properties rewritten on every export.
const ALWAYS: [&str; 3] = ["DTSTAMP", "LAST-MODIFIED", LINE_PROP];

/// The `uid:` tag value of a todo.txt line, if any.
pub fn uid_of(raw: &str) -> Option<&str> {
    raw.split_whitespace().find_map(|tok| {
        tok.strip_prefix("uid:")
            .filter(|v| !v.is_empty() && !v.starts_with('"'))
    })
}

/// Whether `uid` can be stored as a `uid:` tag (and read back by [`uid_of`]).
pub fn is_valid_uid(uid: &str) -> bool {
    !uid.is_empty() && !uid.starts_with('"') && !uid.chars().any(char::is_whitespace)
}

/// `raw` with its `uid:` tag set to `uid` (replacing any existing ones).
pub fn with_uid(raw: &str, uid: &str) -> String {
    match todo::parse_line(raw) {
        Ok(t) => {
            let mut parts = Parts::of(&t);
            set_kv(&mut parts.tokens, "uid", Some(uid));
            parts.render()
        }
        Err(_) => format!("uid:{uid}"),
    }
}

pub fn fields_of_task(t: &Task) -> Fields {
    fields_against(t, "")
}

/// `t`'s fields as compared with a VTODO whose SUMMARY is `summary`: the
/// tag-like words of that SUMMARY that are on the line (a URL imported with
/// it, say) count as summary text, so they neither get dropped from the
/// SUMMARY on export nor duplicated on import.
fn fields_against(t: &Task, summary: &str) -> Fields {
    let mut categories: Vec<String> = t
        .projects
        .iter()
        .filter_map(|p| category(p, false))
        .chain(t.contexts.iter().filter_map(|c| category(c, true)))
        .collect();
    categories.sort();
    categories.dedup();
    Fields {
        summary: summary_text(t, &summary_tags(summary)),
        priority: effective_priority(t).map_or(0, |c| match c {
            'A' => 1,
            'B' => 5,
            _ => 9,
        }),
        due: t.due.as_deref().and_then(iso),
        due_time: t
            .due_time
            .clone()
            .filter(|_| t.due.as_deref().and_then(iso).is_some()),
        start: t.threshold.as_deref().and_then(iso),
        done: t.done,
        completed: if t.done {
            t.done_date.as_deref().and_then(iso)
        } else {
            None
        },
        created: t.created_date.as_deref().and_then(iso),
        categories,
        rule: t.rec.as_deref().map_or(Rule::Absent, rule_of_rec),
    }
}

/// The task's priority: `(X)` on an open line, the `pri:X` tag `x` keeps on
/// a done one (see `Task::mark_done`).
fn effective_priority(t: &Task) -> Option<char> {
    t.priority
        .or_else(|| if t.done { done_priority(&t.raw) } else { None })
}

/// The `pri:X` tag of a done line.
fn done_priority(raw: &str) -> Option<char> {
    raw.split_whitespace().rev().find_map(|tok| {
        let v = tok.strip_prefix("pri:")?;
        let mut chars = v.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_uppercase() => Some(c),
            _ => None,
        }
    })
}

fn iso(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

fn fmt_iso(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// The tag-like words (`+p`, `@c`, `key:value`, URLs) of a SUMMARY.
fn summary_tags(summary: &str) -> Vec<&str> {
    summary
        .split_whitespace()
        .filter(|w| todo::is_meta_token(w))
        .collect()
}

/// `t`'s description words as `todo::body_only` reads them, keeping the
/// tag-like ones listed in `keep`, in line order.
fn summary_text(t: &Task, keep: &[&str]) -> String {
    todo::body_after_priority(&t.clean_raw)
        .split_whitespace()
        .filter(|w| !todo::is_meta_token(w) || keep.contains(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Normalize a tag name into a category: characters that can't appear in a
/// todo.txt tag become `-`; contexts keep a leading `@`.
fn category(name: &str, context: bool) -> Option<String> {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_whitespace() || matches!(c, '+' | '@' | ':') {
                '-'
            } else {
                c
            }
        })
        .collect();
    if clean.is_empty() {
        return None;
    }
    Some(if context { format!("@{clean}") } else { clean })
}

/// A category from another client: `@name` is a context, anything else
/// (with an optional leading `+`) a project.
fn remote_category(raw: &str) -> Option<String> {
    let raw = raw.trim();
    match raw.strip_prefix('@') {
        Some(ctx) => category(ctx, true),
        None => category(raw.strip_prefix('+').unwrap_or(raw), false),
    }
}

/// The category a `+project` / `@context` token stands for.
fn token_category(tok: &str) -> Option<String> {
    if let Some(p) = tok.strip_prefix('+').filter(|p| !p.is_empty()) {
        return category(p, false);
    }
    tok.strip_prefix('@')
        .filter(|c| !c.is_empty())
        .and_then(|c| category(c, true))
}

fn rule_of_rec(rec: &str) -> Rule {
    match recurrence::parse_rec_spec(rec) {
        Some(s) if s.unit != RecUnit::BusinessDay || s.n == 1 => Rule::Simple {
            n: s.n,
            unit: s.unit,
        },
        _ => Rule::Absent,
    }
}

fn rrule_value(n: u32, unit: RecUnit) -> String {
    let freq = match unit {
        RecUnit::Day => "DAILY",
        RecUnit::Week => "WEEKLY",
        RecUnit::Month => "MONTHLY",
        RecUnit::Year => "YEARLY",
        RecUnit::BusinessDay => return "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR".into(),
    };
    if n == 1 {
        format!("FREQ={freq}")
    } else {
        format!("FREQ={freq};INTERVAL={n}")
    }
}

fn rule_of_rrule(value: &str) -> Rule {
    let other = || Rule::Other(value.to_string());
    let mut freq = None;
    let mut interval = 1u32;
    let mut weekdays = false;
    for part in value.split(';').filter(|p| !p.is_empty()) {
        let Some((k, v)) = part.split_once('=') else {
            return other();
        };
        match k.to_ascii_uppercase().as_str() {
            "FREQ" => freq = Some(v.to_ascii_uppercase()),
            "INTERVAL" => match v.parse() {
                Ok(n) if n > 0 => interval = n,
                _ => return other(),
            },
            "BYDAY" => {
                let mut days: Vec<String> = v.split(',').map(str::to_ascii_uppercase).collect();
                days.sort();
                if days != ["FR", "MO", "TH", "TU", "WE"] {
                    return other();
                }
                weekdays = true;
            }
            "WKST" => {}
            _ => return other(),
        }
    }
    let unit = match (freq.as_deref(), weekdays) {
        (Some("WEEKLY"), true) if interval == 1 => RecUnit::BusinessDay,
        (_, true) => return other(),
        (Some("DAILY"), false) => RecUnit::Day,
        (Some("WEEKLY"), false) => RecUnit::Week,
        (Some("MONTHLY"), false) => RecUnit::Month,
        (Some("YEARLY"), false) => RecUnit::Year,
        _ => return other(),
    };
    Rule::Simple { n: interval, unit }
}

/// A DATE or DATE-TIME value as a local calendar date. UTC times (`...Z`)
/// are converted to local time; floating and `TZID` times use their date.
fn date_value(v: &str) -> Option<NaiveDate> {
    let v = v.trim();
    if let Some(utc) = v.strip_suffix('Z')
        && let Ok(dt) = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S")
    {
        return Some(
            Utc.from_utc_datetime(&dt)
                .with_timezone(&Local)
                .date_naive(),
        );
    }
    NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok()
}

/// A DATE or DATE-TIME value as a local date plus, for a DATE-TIME, its
/// local `HH:MM`. UTC times are converted to local time; floating and `TZID`
/// times are taken as written.
fn date_time_value(v: &str) -> Option<(NaiveDate, Option<String>)> {
    let v = v.trim();
    if let Some(utc) = v.strip_suffix('Z')
        && let Ok(dt) = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S")
    {
        let local = Utc.from_utc_datetime(&dt).with_timezone(&Local);
        return Some((local.date_naive(), Some(local.format("%H:%M").to_string())));
    }
    if let Ok(dt) = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S") {
        return Some((dt.date(), Some(dt.format("%H:%M").to_string())));
    }
    Some((date_value(v)?, None))
}

/// `CREATED`/`COMPLETED` must be UTC date-times; todo.txt only has dates.
/// Local noon keeps the calendar date intact when read back in any zone.
fn utc_noon(d: NaiveDate) -> String {
    let noon = d.and_hms_opt(12, 0, 0).expect("noon is a valid time");
    let utc = Local
        .from_local_datetime(&noon)
        .earliest()
        .map_or_else(|| Utc.from_utc_datetime(&noon), |l| l.with_timezone(&Utc));
    stamp(utc)
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

/// A parsed `.ics` file with its master VTODO located.
#[derive(Debug, Clone)]
pub struct Vtodo {
    props: Vec<Prop>,
    span: Span,
}

impl Vtodo {
    /// `None` when the file holds no VTODO (e.g. a VEVENT in a mixed calendar).
    pub fn parse(text: &str) -> Option<Self> {
        let props = ical::parse(text);
        let span = ical::master_vtodo(&props)?;
        Some(Self { props, span })
    }

    fn get<'a>(&'a self, name: &'a str) -> Option<&'a Prop> {
        self.all(name).next()
    }

    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Prop> {
        self.span
            .own
            .iter()
            .map(|&i| &self.props[i])
            .filter(move |p| p.name == name)
    }

    pub fn uid(&self) -> Option<String> {
        self.get("UID")
            .map(|p| ical::unescape_text(&p.value).trim().to_string())
    }

    /// The todo.txt line tuxedo stored on its last export of this item.
    /// A value spanning several lines isn't one todo.txt line, so it's
    /// ignored (the mapped fields rebuild the line instead).
    pub fn line(&self) -> Option<String> {
        self.get(LINE_PROP)
            .map(|p| ical::unescape_text(&p.value))
            .filter(|l| !l.trim().is_empty() && !l.contains(['\n', '\r']))
    }

    pub fn fields(&self) -> Fields {
        let date = |name| self.get(name).and_then(|p| date_value(&p.value));
        let due = self.get("DUE").and_then(|p| date_time_value(&p.value));
        let status = self
            .get("STATUS")
            .map(|p| p.value.trim().to_ascii_uppercase());
        let done = match status.as_deref() {
            Some(s) => s == "COMPLETED",
            None => self.get("COMPLETED").is_some(),
        };
        let summary = self
            .get("SUMMARY")
            .map(|p| ical::unescape_text(&p.value))
            .unwrap_or_default();
        let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
        // `+p`/`@c` words of the SUMMARY become tags on the line, so they
        // count as categories just like CATEGORIES.
        let mut categories: Vec<String> = self
            .all("CATEGORIES")
            .flat_map(|p| ical::split_list(&p.value))
            .filter_map(|c| remote_category(&ical::unescape_text(c)))
            .chain(
                summary_tags(&summary)
                    .into_iter()
                    .filter_map(token_category),
            )
            .collect();
        categories.sort();
        categories.dedup();
        Fields {
            summary,
            priority: self
                .get("PRIORITY")
                .and_then(|p| p.value.trim().parse::<u8>().ok())
                .map_or(0, |n| match n {
                    1..=4 => 1,
                    5 => 5,
                    6..=9 => 9,
                    _ => 0,
                }),
            due: due.as_ref().map(|(d, _)| *d),
            due_time: due.and_then(|(_, t)| t),
            start: date("DTSTART"),
            done,
            completed: if done { date("COMPLETED") } else { None },
            created: date("CREATED"),
            categories,
            rule: self
                .get("RRULE")
                .map_or(Rule::Absent, |p| rule_of_rrule(p.value.trim())),
        }
    }
}

/// Properties for `fields` (restricted to `which`), plus the always-managed
/// stamp and line properties.
fn managed_props(f: &Fields, which: &[Field], line: &str, now: DateTime<Utc>) -> Vec<Prop> {
    let mut out = vec![
        Prop::new("DTSTAMP", "", stamp(now)),
        Prop::new("LAST-MODIFIED", "", stamp(now)),
    ];
    for field in which {
        match field {
            Field::Summary if !f.summary.is_empty() => {
                out.push(Prop::new("SUMMARY", "", ical::escape_text(&f.summary)));
            }
            Field::Priority if f.priority != 0 => {
                out.push(Prop::new("PRIORITY", "", f.priority.to_string()));
            }
            Field::Due => {
                if let Some(d) = f.due {
                    let date = d.format("%Y%m%d");
                    out.push(match &f.due_time {
                        // Floating local time, as written on the line.
                        Some(t) => Prop::new("DUE", "", format!("{date}T{}00", t.replace(':', ""))),
                        None => Prop::new("DUE", ";VALUE=DATE", date.to_string()),
                    });
                }
            }
            Field::Start => {
                if let Some(d) = f.start {
                    let date = d.format("%Y%m%d");
                    // Same value type as DUE (RFC 5545): midnight when DUE
                    // carries a time.
                    out.push(match f.due_time {
                        Some(_) => Prop::new("DTSTART", "", format!("{date}T000000")),
                        None => Prop::new("DTSTART", ";VALUE=DATE", date.to_string()),
                    });
                }
            }
            Field::Status if f.done => {
                out.push(Prop::new("STATUS", "", "COMPLETED"));
                if let Some(d) = f.completed {
                    out.push(Prop::new("COMPLETED", "", utc_noon(d)));
                }
                out.push(Prop::new("PERCENT-COMPLETE", "", "100"));
            }
            Field::Status => out.push(Prop::new("STATUS", "", "NEEDS-ACTION")),
            Field::Created => {
                if let Some(d) = f.created {
                    out.push(Prop::new("CREATED", "", utc_noon(d)));
                }
            }
            Field::Categories if !f.categories.is_empty() => {
                let list: Vec<String> = f.categories.iter().map(|c| ical::escape_text(c)).collect();
                out.push(Prop::new("CATEGORIES", "", list.join(",")));
            }
            Field::Rule => match &f.rule {
                Rule::Simple { n, unit } => {
                    out.push(Prop::new("RRULE", "", rrule_value(*n, *unit)))
                }
                Rule::Other(v) => out.push(Prop::new("RRULE", "", v.clone())),
                Rule::Absent => {}
            },
            _ => {}
        }
    }
    out.push(Prop::new(LINE_PROP, "", ical::escape_text(line)));
    out
}

/// A fresh `.ics` for `task` (whose raw line is stored in `X-TUXEDO-LINE`).
pub fn new_ics(uid: &str, task: &Task, now: DateTime<Utc>) -> String {
    let mut props = vec![
        Prop::new("BEGIN", "", "VCALENDAR"),
        Prop::new("VERSION", "", "2.0"),
        Prop::new("PRODID", "", PRODID),
        Prop::new("BEGIN", "", "VTODO"),
        Prop::new("UID", "", ical::escape_text(uid)),
    ];
    props.extend(managed_props(
        &fields_of_task(task),
        &Field::ALL,
        &task.raw,
        now,
    ));
    props.push(Prop::new("END", "", "VTODO"));
    props.push(Prop::new("END", "", "VCALENDAR"));
    ical::serialize(&props)
}

/// `existing` rewritten to match `task`: only properties of fields that
/// differ are replaced, so alarms, descriptions, time-of-day due dates, and
/// other clients' extensions survive. A recurrence rule tuxedo can't express
/// is kept rather than dropped, unless the line's `rec:` itself changed since
/// the last export.
pub fn update_ics(existing: &Vtodo, task: &Task, now: DateTime<Utc>) -> String {
    let old = existing.fields();
    let new = fields_against(task, &old.summary);
    // An inexpressible rule never reaches the line on import, so the line's
    // `rec:` replaces it only when the user edited `rec:` since the last
    // export (removing `rec:` can't express the rule either: kept).
    let keep_rule = matches!(old.rule, Rule::Other(_))
        && (new.rule == Rule::Absent || {
            let stored = existing.line();
            let stored_rec = stored
                .as_deref()
                .and_then(|l| todo::parse_line(l).ok())
                .and_then(|t| t.rec);
            stored_rec == task.rec
        });
    let changed: Vec<Field> = Field::ALL
        .into_iter()
        .filter(|f| f.differs(&old, &new))
        .filter(|f| !(*f == Field::Rule && keep_rule))
        .collect();
    let mut replaced: Vec<&str> = changed.iter().flat_map(|f| f.props()).copied().collect();
    replaced.extend(ALWAYS);
    let mut props = Vec::with_capacity(existing.props.len() + ALWAYS.len() + changed.len());
    for (i, p) in existing.props.iter().enumerate() {
        if i == existing.span.end {
            props.extend(managed_props(&new, &changed, &task.raw, now));
        }
        if existing.span.own.binary_search(&i).is_ok() && replaced.contains(&p.name.as_str()) {
            continue;
        }
        props.push(p.clone());
    }
    ical::serialize(&props)
}

/// The todo.txt line for a VTODO whose mapped fields are `remote`.
///
/// `base` is the line to start from: the current todo.txt line, or the
/// stored `X-TUXEDO-LINE` for an item new to this todo.txt. When nothing
/// mapped differs, `base` comes back verbatim (lossless round trip);
/// otherwise only the differing fields are rewritten, keeping every other
/// token (`note:`, `id:`, links, ...).
pub fn import_line(base: Option<&str>, remote: &Fields, uid: &str, today: NaiveDate) -> String {
    let base = base.and_then(|b| todo::parse_line(b).ok());
    let (mut parts, mut old) = match &base {
        Some(t) => (Parts::of(t), fields_against(t, &remote.summary)),
        None => (Parts::default(), Fields::default()),
    };
    // Without CREATED (another client's item), the line's date stands: it
    // was never exported, so its absence is no change. Likewise a missing
    // COMPLETED keeps the line's completion date.
    if remote.created.is_none() {
        old.created = None;
    }
    if remote.completed.is_none() {
        old.completed = None;
    }
    if let Some(t) = &base
        && old == *remote
        && uid_of(&t.raw) == Some(uid)
    {
        return t.raw.clone();
    }
    if old.summary != remote.summary {
        let words: Vec<&str> = remote.summary.split_whitespace().collect();
        let mut tokens: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        // Keep the line's tags, minus the ones the new summary already holds
        // (a URL it came with).
        tokens.extend(
            parts
                .tokens
                .drain(..)
                .filter(|t| todo::is_meta_token(t) && !words.contains(&t.as_str())),
        );
        parts.tokens = tokens;
    }
    if old.categories != remote.categories {
        let removed: Vec<&String> = old
            .categories
            .iter()
            .filter(|c| !remote.categories.contains(c))
            .collect();
        parts
            .tokens
            .retain(|t| token_category(t).is_none_or(|c| !removed.contains(&&c)));
        // A new summary may already carry the tag.
        let present: Vec<String> = parts
            .tokens
            .iter()
            .filter_map(|t| token_category(t))
            .collect();
        for c in remote
            .categories
            .iter()
            .filter(|c| !old.categories.contains(c) && !present.contains(c))
        {
            parts.tokens.push(match c.strip_prefix('@') {
                Some(ctx) => format!("@{ctx}"),
                None => format!("+{c}"),
            });
        }
    }
    if old.due != remote.due || old.due_time != remote.due_time {
        let due = remote
            .due
            .map(|d| todo::join_due(&fmt_iso(d), remote.due_time.as_deref()));
        set_kv(&mut parts.tokens, "due", due.as_deref());
    }
    if old.start != remote.start {
        set_kv(&mut parts.tokens, "t", remote.start.map(fmt_iso).as_deref());
    }
    if old.rule != remote.rule {
        match &remote.rule {
            Rule::Absent => set_kv(&mut parts.tokens, "rec", None),
            Rule::Simple { n, unit } => {
                // Keep the line's anchoring; calendar rules are due-anchored.
                let strict = parts
                    .tokens
                    .iter()
                    .find_map(|t| t.strip_prefix("rec:"))
                    .and_then(recurrence::parse_rec_spec)
                    .is_none_or(|s| s.strict);
                let unit = match unit {
                    RecUnit::Day => 'd',
                    RecUnit::BusinessDay => 'b',
                    RecUnit::Week => 'w',
                    RecUnit::Month => 'm',
                    RecUnit::Year => 'y',
                };
                let value = format!("{}{n}{unit}", if strict { "+" } else { "" });
                set_kv(&mut parts.tokens, "rec", Some(&value));
            }
            Rule::Other(_) => {}
        }
    }
    // The line's priority, wherever it sits: `(X)` when open, `pri:X` when
    // done (see `Task::mark_done`). Placed after the status is settled.
    let mut priority = base.as_ref().and_then(effective_priority);
    if old.priority != remote.priority {
        priority = match remote.priority {
            1 => Some('A'),
            5 => Some('B'),
            9 => Some('C'),
            _ => None,
        };
    }
    if old.created != remote.created {
        parts.created = remote.created.map(fmt_iso);
    }
    if old.done != remote.done || old.completed != remote.completed {
        if remote.done {
            let date = fmt_iso(remote.completed.unwrap_or(today));
            parts.done = true;
            parts.created.get_or_insert_with(|| date.clone());
            parts.done_date = Some(date);
        } else {
            parts.done = false;
            parts.done_date = None;
        }
    }
    if base.is_none() && parts.created.is_none() {
        parts.created = Some(fmt_iso(today));
    }
    if parts.done {
        // A done line keeps its priority as a trailing `pri:X` tag.
        parts.priority = None;
        set_kv(
            &mut parts.tokens,
            "pri",
            priority.map(String::from).as_deref(),
        );
    } else {
        parts.priority = priority;
        set_kv(&mut parts.tokens, "pri", None);
    }
    set_kv(&mut parts.tokens, "uid", Some(uid));
    // A summary starting with `x `, `(A) `, or a date would read back as a
    // prefix field; a creation date (after a completion date when done)
    // before it keeps it text.
    if parts.body_reads_as_prefix() {
        let date = fmt_iso(today);
        if parts.done {
            parts.done_date.get_or_insert_with(|| date.clone());
        }
        parts.created.get_or_insert(date);
    }
    parts.render()
}

/// A todo.txt line split into its prefix fields and body tokens. A quoted
/// `key:"..."` value stays one token.
#[derive(Debug, Default)]
struct Parts {
    done: bool,
    done_date: Option<String>,
    priority: Option<char>,
    created: Option<String>,
    tokens: Vec<String>,
}

impl Parts {
    fn of(t: &Task) -> Self {
        let mut tokens: Vec<String> = Vec::new();
        let mut open = false;
        for word in todo::body_after_priority(&t.raw).split_whitespace() {
            match tokens.last_mut() {
                Some(last) if open => {
                    last.push(' ');
                    last.push_str(word);
                    open = !word.contains('"');
                }
                _ => {
                    open = word
                        .split_once(":\"")
                        .is_some_and(|(_, rest)| !rest.contains('"'));
                    tokens.push(word.to_string());
                }
            }
        }
        Self {
            done: t.done,
            done_date: t.done_date.clone(),
            priority: t.priority,
            created: t.created_date.clone(),
            tokens,
        }
    }

    fn render(&self) -> String {
        let mut s = String::new();
        if self.done {
            s.push_str("x ");
            if let Some(d) = &self.done_date {
                s.push_str(d);
                s.push(' ');
            }
        }
        if let Some(p) = self.priority {
            s.push('(');
            s.push(p);
            s.push_str(") ");
        }
        if let Some(c) = &self.created {
            s.push_str(c);
            s.push(' ');
        }
        s.push_str(&self.tokens.join(" "));
        s.trim_end().to_string()
    }

    /// Whether rendering would let the first body token be parsed as a
    /// prefix field (`x`, a priority, or a date).
    fn body_reads_as_prefix(&self) -> bool {
        todo::body_after_priority(&self.render()) != self.tokens.join(" ")
    }
}

/// Set the first `key:` token to `value` and drop the rest; `None` removes
/// them all. Appends when missing.
fn set_kv(tokens: &mut Vec<String>, key: &str, value: Option<&str>) {
    let prefix = format!("{key}:");
    let mut placed = false;
    tokens.retain_mut(|t| {
        let is_key = t
            .strip_prefix(&prefix)
            .is_some_and(|v| !v.is_empty() && !v.starts_with('"'));
        if !is_key {
            return true;
        }
        match value {
            Some(v) if !placed => {
                *t = format!("{prefix}{v}");
                placed = true;
                true
            }
            _ => false,
        }
    });
    if !placed && let Some(v) = value {
        tokens.push(format!("{prefix}{v}"));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn task(raw: &str) -> Task {
        todo::parse_line(raw).unwrap()
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 5, 6).unwrap()
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 5, 6, 8, 0, 0).unwrap()
    }

    const RICH: &str = "(B) 2026-01-02 Call mom +family @phone due:2026-07-01 t:2026-06-25 \
                        rec:+1m note:\"ask, about; june\" id:7 uid:abc";

    #[test]
    fn export_reads_back_as_the_same_fields() {
        for raw in [
            RICH,
            "x 2026-03-04 2026-01-02 Done thing +p",
            "x Done without dates",
            "(D) weekdays rec:1b",
            "every other weekday rec:2b",
            "Relative threshold t:-3d due:2026-02-30",
            "(A) Timed call due:2026-07-01T09:30 t:2026-06-28",
            "x 2026-05-06 2026-05-01 Paid rent due:2026-05-05T18:00 pri:A",
            "plan status:in_review id:3 p:1 updated:2026-05-01",
        ] {
            let t = task(raw);
            let v = Vtodo::parse(&new_ics("u", &t, now())).unwrap();
            assert_eq!(v.fields(), fields_of_task(&t), "{raw}");
            assert_eq!(v.line().as_deref(), Some(raw));
            assert_eq!(v.uid().as_deref(), Some("u"));
        }
    }

    #[test]
    fn export_maps_fields_to_properties() {
        let ics = new_ics("abc", &task(RICH), now());
        for want in [
            "SUMMARY:Call mom\r\n",
            "PRIORITY:5\r\n",
            "DUE;VALUE=DATE:20260701\r\n",
            "DTSTART;VALUE=DATE:20260625\r\n",
            "STATUS:NEEDS-ACTION\r\n",
            "CATEGORIES:@phone,family\r\n",
            "RRULE:FREQ=MONTHLY\r\n",
        ] {
            assert!(ics.contains(want), "missing {want:?} in {ics}");
        }
    }

    #[test]
    fn import_is_lossless_when_mapped_fields_match() {
        let t = task(RICH);
        let fields = fields_of_task(&t);
        assert_eq!(import_line(Some(RICH), &fields, "abc", today()), RICH);
    }

    #[test]
    fn import_rewrites_only_changed_fields_and_keeps_other_tokens() {
        let mut remote = fields_of_task(&task(RICH));
        remote.summary = "Call dad".into();
        remote.priority = 1;
        remote.due = NaiveDate::from_ymd_opt(2026, 7, 3);
        remote.categories = vec!["@phone".into(), "home".into()];
        let line = import_line(Some(RICH), &remote, "abc", today());
        assert_eq!(
            line,
            "(A) 2026-01-02 Call dad @phone due:2026-07-03 t:2026-06-25 rec:+1m \
             note:\"ask, about; june\" id:7 uid:abc +home"
        );
    }

    #[test]
    fn import_completion_keeps_priority_as_pri_tag_and_uses_completed_date() {
        let mut remote = fields_of_task(&task(RICH));
        remote.done = true;
        remote.completed = NaiveDate::from_ymd_opt(2026, 5, 1);
        let line = import_line(Some(RICH), &remote, "abc", today());
        assert!(
            line.starts_with("x 2026-05-01 2026-01-02 Call mom"),
            "{line}"
        );
        let back = task(&line);
        assert!(back.done);
        assert_eq!(back.priority, None);
        assert!(line.ends_with(" pri:B"), "{line}");
        // The done line exports the same priority, so nothing differs.
        assert_eq!(fields_of_task(&back), remote);
        // Reopening remotely restores `(B)`, as `x` does in tuxedo.
        let mut reopened = remote.clone();
        reopened.done = false;
        reopened.completed = None;
        let line = import_line(Some(&line), &reopened, "abc", today());
        assert!(line.starts_with("(B) 2026-01-02 Call mom"), "{line}");
        assert!(!line.contains("pri:"), "{line}");
    }

    #[test]
    fn pri_tag_round_trips_and_follows_remote_priority_changes() {
        let done = "x 2026-05-06 2026-05-01 Paid rent +home pri:A uid:r";
        let fields = fields_of_task(&task(done));
        assert_eq!(fields.priority, 1);
        let ics = new_ics("r", &task(done), now());
        assert!(ics.contains("PRIORITY:1\r\n"), "{ics}");
        assert!(ics.contains("STATUS:COMPLETED\r\n"), "{ics}");
        assert_eq!(import_line(Some(done), &fields, "r", today()), done);
        let mut remote = fields;
        remote.priority = 5;
        assert_eq!(
            import_line(Some(done), &remote, "r", today()),
            "x 2026-05-06 2026-05-01 Paid rent +home pri:B uid:r"
        );
        remote.priority = 0;
        assert_eq!(
            import_line(Some(done), &remote, "r", today()),
            "x 2026-05-06 2026-05-01 Paid rent +home uid:r"
        );
    }

    #[test]
    fn timed_due_maps_to_a_date_time_due() {
        let raw = "(A) Dentist due:2026-07-01T09:30 t:2026-06-28 uid:d";
        let ics = new_ics("d", &task(raw), now());
        assert!(ics.contains("DUE:20260701T093000\r\n"), "{ics}");
        assert!(ics.contains("DTSTART:20260628T000000\r\n"), "{ics}");
        let fields = Vtodo::parse(&ics).unwrap().fields();
        assert_eq!(fields.due_time.as_deref(), Some("09:30"));
        assert_eq!(import_line(Some(raw), &fields, "d", today()), raw);

        // Another app moves the time: only the `due:` token changes.
        let mut remote = fields.clone();
        remote.due_time = Some("14:15".into());
        assert_eq!(
            import_line(Some(raw), &remote, "d", today()),
            "(A) Dentist due:2026-07-01T14:15 t:2026-06-28 uid:d"
        );
        // ...or drops it: back to a plain date.
        remote.due_time = None;
        assert_eq!(
            import_line(Some(raw), &remote, "d", today()),
            "(A) Dentist due:2026-07-01 t:2026-06-28 uid:d"
        );

        // Dropping the time in todo.txt rewrites DUE and DTSTART as DATEs.
        let v = Vtodo::parse(&ics).unwrap();
        let out = update_ics(
            &v,
            &task("(A) Dentist due:2026-07-01 t:2026-06-28 uid:d"),
            now(),
        );
        assert!(out.contains("DUE;VALUE=DATE:20260701\r\n"), "{out}");
        assert!(out.contains("DTSTART;VALUE=DATE:20260628\r\n"), "{out}");
        assert_eq!(out.matches("DTSTART").count(), 1, "{out}");
    }

    #[test]
    fn utc_due_time_reads_as_local_wall_clock() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:z\r\nSUMMARY:Call\r\n\
                   DUE:20260701T120000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let fields = Vtodo::parse(ics).unwrap().fields();
        let utc = Utc.with_ymd_and_hms(2026, 7, 1, 12, 0, 0).unwrap();
        let local = utc.with_timezone(&Local);
        assert_eq!(fields.due, Some(local.date_naive()));
        assert_eq!(fields.due_time, Some(local.format("%H:%M").to_string()));
    }

    #[test]
    fn summary_edit_keeps_status_subtask_and_updated_tags() {
        let raw = "(B) 2026-05-01 Draft spec status:in_review id:4 p:1 updated:2026-05-02 uid:s";
        let mut remote = fields_of_task(&task(raw));
        remote.summary = "Draft final spec".into();
        assert_eq!(
            import_line(Some(raw), &remote, "s", today()),
            "(B) 2026-05-01 Draft final spec status:in_review id:4 p:1 updated:2026-05-02 uid:s"
        );
    }

    #[test]
    fn import_without_base_builds_a_line() {
        let remote = Fields {
            summary: "Water plants".into(),
            priority: 1,
            due: NaiveDate::from_ymd_opt(2026, 5, 9),
            categories: vec!["@home".into(), "garden".into()],
            rule: Rule::Simple {
                n: 1,
                unit: RecUnit::Week,
            },
            ..Fields::default()
        };
        let line = import_line(None, &remote, "x-1", today());
        assert_eq!(
            line,
            "(A) 2026-05-06 Water plants @home +garden due:2026-05-09 rec:+1w uid:x-1"
        );
    }

    #[test]
    fn update_keeps_unknown_properties_and_unchanged_fields() {
        let existing = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:abc\r\nSUMMARY:Call mom\r\n\
                        DESCRIPTION:Bring notes\r\nDUE;TZID=Europe/Berlin:20260701T090000\r\n\
                        BEGIN:VALARM\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let v = Vtodo::parse(existing).unwrap();
        // `TZID` times read as their wall-clock time, so a matching timed
        // `due:` leaves the property (and its zone) alone.
        let out = update_ics(
            &v,
            &task("(A) Call mom due:2026-07-01T09:00 uid:abc"),
            now(),
        );
        assert!(out.contains("DESCRIPTION:Bring notes\r\n"), "{out}");
        assert!(
            out.contains("DUE;TZID=Europe/Berlin:20260701T090000\r\n"),
            "{out}"
        );
        assert!(out.contains("TRIGGER:-PT15M\r\n"), "{out}");
        assert!(out.contains("PRIORITY:1\r\n"), "{out}");
        assert!(out.contains("X-TUXEDO-LINE:(A) Call mom due:2026-07-01T09:00 uid:abc\r\n"));
        assert_eq!(out.matches("SUMMARY:").count(), 1);
    }

    #[test]
    fn rrule_mapping() {
        assert_eq!(
            rule_of_rrule("FREQ=WEEKLY;INTERVAL=2"),
            Rule::Simple {
                n: 2,
                unit: RecUnit::Week
            }
        );
        assert_eq!(
            rule_of_rrule("FREQ=WEEKLY;BYDAY=FR,MO,TU,WE,TH"),
            Rule::Simple {
                n: 1,
                unit: RecUnit::BusinessDay
            }
        );
        assert!(matches!(
            rule_of_rrule("FREQ=MONTHLY;BYMONTHDAY=15"),
            Rule::Other(_)
        ));
        // An inexpressible remote rule is never dropped by a todo-side update
        // that leaves `rec:` alone.
        let existing = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:a\r\nSUMMARY:Rent\r\n\
                        RRULE:FREQ=MONTHLY;BYMONTHDAY=1\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let v = Vtodo::parse(existing).unwrap();
        let out = update_ics(&v, &task("Pay rent uid:a"), now());
        assert!(out.contains("RRULE:FREQ=MONTHLY;BYMONTHDAY=1\r\n"), "{out}");
    }

    #[test]
    fn remote_rule_edit_survives_a_later_todo_edit() {
        // Exported as `rec:1m`, then changed on the server to a rule with no
        // `rec:` form: import leaves the line's `rec:1m`.
        let line = "Pay rent rec:1m uid:a";
        let exported = new_ics("a", &task(line), now());
        assert!(exported.contains("RRULE:FREQ=MONTHLY\r\n"), "{exported}");
        let remote = exported.replace(
            "RRULE:FREQ=MONTHLY\r\n",
            "RRULE:FREQ=MONTHLY;BYMONTHDAY=1\r\n",
        );
        let v = Vtodo::parse(&remote).unwrap();
        assert_eq!(import_line(Some(line), &v.fields(), "a", today()), line);
        // A later todo edit that doesn't touch `rec:` keeps the remote rule.
        let out = update_ics(&v, &task("(A) Pay rent rec:1m uid:a"), now());
        assert!(out.contains("RRULE:FREQ=MONTHLY;BYMONTHDAY=1\r\n"), "{out}");
        assert!(out.contains("PRIORITY:1\r\n"), "{out}");
        assert_eq!(out.matches("RRULE").count(), 1, "{out}");
        // Editing `rec:` itself replaces it.
        let out = update_ics(&v, &task("Pay rent rec:2m uid:a"), now());
        assert!(!out.contains("BYMONTHDAY"), "{out}");
        assert_eq!(out.matches("RRULE:FREQ=MONTHLY").count(), 1, "{out}");
    }

    #[test]
    fn missing_remote_completed_keeps_the_line_done_date() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:r\r\nSUMMARY:Water plants\r\n\
                   STATUS:COMPLETED\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let fields = Vtodo::parse(ics).unwrap().fields();
        let line = import_line(None, &fields, "r", today());
        assert_eq!(line, "x 2026-05-06 2026-05-06 Water plants uid:r");
        let later = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        assert_eq!(import_line(Some(&line), &fields, "r", later), line);
        let mut remote = fields;
        remote.summary = "Water the plants".into();
        assert_eq!(
            import_line(Some(&line), &remote, "r", later),
            "x 2026-05-06 2026-05-06 Water the plants uid:r"
        );
    }

    #[test]
    fn multi_line_stored_line_is_ignored() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:u\r\nSUMMARY:Hello Injected line\r\n\
                   X-TUXEDO-LINE:Hello uid:u\\nInjected line\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let v = Vtodo::parse(ics).unwrap();
        assert_eq!(v.line(), None);
        let line = import_line(v.line().as_deref(), &v.fields(), "u", today());
        assert_eq!(line, "2026-05-06 Hello Injected line uid:u");
    }

    #[test]
    fn with_uid_replaces_duplicates() {
        assert_eq!(with_uid("Task uid:a note uid:b", "c"), "Task uid:c note");
        assert_eq!(uid_of("Task uid:\"q\" uid:z"), Some("z"));
    }

    #[test]
    fn summary_url_round_trips_without_duplication_or_loss() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:r\r\n\
                   SUMMARY:Read https://example.com/a +news\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
        let line = import_line(None, &Vtodo::parse(ics).unwrap().fields(), "r", today());
        assert_eq!(line, "2026-05-06 Read https://example.com/a +news uid:r");

        // Two remote edits: the URL and tag stay once.
        let edited = ics.replace("END:VTODO", "PRIORITY:1\r\nEND:VTODO");
        let line = import_line(
            Some(&line),
            &Vtodo::parse(&edited).unwrap().fields(),
            "r",
            today(),
        );
        assert_eq!(
            line,
            "(A) 2026-05-06 Read https://example.com/a +news uid:r"
        );
        let edited = edited.replace("PRIORITY:1", "PRIORITY:5");
        let v = Vtodo::parse(&edited).unwrap();
        let line = import_line(Some(&line), &v.fields(), "r", today());
        assert_eq!(
            line,
            "(B) 2026-05-06 Read https://example.com/a +news uid:r"
        );
        assert_eq!(import_line(Some(&line), &v.fields(), "r", today()), line);

        // A todo edit leaves SUMMARY and CATEGORIES alone...
        let out = update_ics(&v, &task(&line.replace("(B)", "(A)")), now());
        assert!(
            out.contains("SUMMARY:Read https://example.com/a +news\r\n"),
            "{out}"
        );
        assert!(out.contains("PRIORITY:1\r\n"), "{out}");
        assert!(!out.contains("CATEGORIES"), "{out}");
        // ...and a summary edit keeps the URL in it.
        let out = update_ics(&v, &task(&line.replace("Read", "Read soon")), now());
        assert!(
            out.contains("SUMMARY:Read soon https://example.com/a +news\r\n"),
            "{out}"
        );
    }

    #[test]
    fn remote_summary_that_looks_like_a_prefix_stays_text() {
        for (base, summary) in [
            ("Buy milk uid:r", "x ray at clinic"),
            ("Buy milk uid:r", "(A) is a grade"),
            ("Buy milk uid:r", "2026-01-01 recap"),
            ("(B) Buy milk uid:r", "2026-01-01 recap"),
            ("x Buy milk uid:r", "2026-01-01 recap"),
        ] {
            let mut remote = fields_of_task(&task(base));
            remote.summary = summary.into();
            let line = import_line(Some(base), &remote, "r", today());
            let back = task(&line);
            assert_eq!(back.done, task(base).done, "{line}");
            assert_eq!(back.priority, task(base).priority, "{line}");
            assert_eq!(todo::body_only(&line), summary, "{line}");
            assert_eq!(import_line(Some(&line), &remote, "r", today()), line);
        }
    }

    #[test]
    fn missing_remote_created_keeps_the_line_date() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:r\r\nSUMMARY:Water plants\r\n\
                   END:VTODO\r\nEND:VCALENDAR\r\n";
        let fields = Vtodo::parse(ics).unwrap().fields();
        let line = import_line(None, &fields, "r", today());
        assert_eq!(line, "2026-05-06 Water plants uid:r");
        let later = NaiveDate::from_ymd_opt(2026, 6, 1).unwrap();
        assert_eq!(import_line(Some(&line), &fields, "r", later), line);
        let mut remote = fields;
        remote.priority = 1;
        assert_eq!(
            import_line(Some(&line), &remote, "r", later),
            "(A) 2026-05-06 Water plants uid:r"
        );
    }
}
