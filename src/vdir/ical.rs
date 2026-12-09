//! Minimal iCalendar (RFC 5545) content-line handling: unfolding, folding,
//! property parsing, and TEXT escaping. Just enough to round-trip VTODO files
//! in a vdir; values stay raw (escaped) and are decoded on demand, so
//! properties tuxedo doesn't understand are written back byte-for-byte.

/// One content line: `NAME;PARAMS:VALUE`. `BEGIN`/`END` component markers are
/// ordinary properties whose value is the component name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prop {
    /// Upper-cased property name (`SUMMARY`, `BEGIN`, ...).
    pub name: String,
    /// Raw parameter text including its leading `;`, or empty.
    pub params: String,
    /// Raw value, still escaped.
    pub value: String,
}

impl Prop {
    pub fn new(name: &str, params: &str, value: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            params: params.to_string(),
            value: value.into(),
        }
    }

    fn is_marker(&self, marker: &str, component: &str) -> bool {
        self.name == marker && self.value.trim().eq_ignore_ascii_case(component)
    }
}

/// Unfold and split `text` into content lines. Accepts CRLF or bare LF line
/// endings; a line starting with a space or tab continues the previous one.
/// Lines without a `:` are dropped.
pub fn parse(text: &str) -> Vec<Prop> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(cont) = line.strip_prefix([' ', '\t']) {
            if let Some(cur) = current.as_mut() {
                cur.push_str(cont);
            }
            continue;
        }
        if let Some(prop) = current.take().as_deref().and_then(parse_content_line) {
            out.push(prop);
        }
        if !line.is_empty() {
            current = Some(line.to_string());
        }
    }
    if let Some(prop) = current.as_deref().and_then(parse_content_line) {
        out.push(prop);
    }
    out
}

fn parse_content_line(line: &str) -> Option<Prop> {
    let name_end = line.find([';', ':'])?;
    if name_end == 0 {
        return None;
    }
    let rest = &line[name_end..];
    // The value starts after the first `:` outside a quoted parameter value.
    let mut quoted = false;
    for (i, c) in rest.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => {
                return Some(Prop {
                    name: line[..name_end].to_ascii_uppercase(),
                    params: rest[..i].to_string(),
                    value: rest[i + 1..].to_string(),
                });
            }
            _ => {}
        }
    }
    None
}

/// Serialize content lines with CRLF endings, folding each at 75 octets
/// without splitting a UTF-8 character.
pub fn serialize(props: &[Prop]) -> String {
    let mut out = String::new();
    for p in props {
        let mut used = 0;
        for part in [p.name.as_str(), p.params.as_str(), ":", p.value.as_str()] {
            for c in part.chars() {
                let len = c.len_utf8();
                if used + len > 75 {
                    out.push_str("\r\n ");
                    used = 1;
                }
                out.push(c);
                used += len;
            }
        }
        out.push_str("\r\n");
    }
    out
}

/// Escape a TEXT value: backslash, `;`, `,`, and newlines.
pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Undo [`escape_text`]. `\n`/`\N` become a newline; any other escaped
/// character stands for itself, and a trailing lone backslash is kept.
pub fn unescape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(e) => out.push(e),
            None => out.push('\\'),
        }
    }
    out
}

/// Split a multi-valued TEXT property (e.g. `CATEGORIES`) on unescaped
/// commas. The pieces are still escaped.
pub fn split_list(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            ',' => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// A component's position in a property list: the indices of its `BEGIN`
/// and matching `END`, plus the indices of its own properties (excluding
/// those of nested components such as `VALARM`).
#[derive(Debug, Clone)]
pub struct Span {
    pub end: usize,
    pub own: Vec<usize>,
}

/// The master VTODO: the first one without a `RECURRENCE-ID` (an override of
/// a single occurrence), falling back to the first VTODO at all.
pub fn master_vtodo(props: &[Prop]) -> Option<Span> {
    let mut first = None;
    let mut i = 0;
    while i < props.len() {
        if props[i].is_marker("BEGIN", "VTODO") {
            let span = span_at(props, i)?;
            if !span.own.iter().any(|&j| props[j].name == "RECURRENCE-ID") {
                return Some(span);
            }
            i = span.end;
            first.get_or_insert(span);
        }
        i += 1;
    }
    first
}

fn span_at(props: &[Prop], begin: usize) -> Option<Span> {
    let mut depth = 0usize;
    let mut own = Vec::new();
    for (j, p) in props.iter().enumerate().skip(begin + 1) {
        match p.name.as_str() {
            "BEGIN" => depth += 1,
            "END" if depth == 0 => return Some(Span { end: j, own }),
            "END" => depth -= 1,
            _ if depth == 0 => own.push(j),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn folds_long_lines_at_75_octets_without_splitting_chars() {
        let value = "ä".repeat(60) + &"x".repeat(50);
        let out = serialize(&[Prop::new("SUMMARY", "", value.clone())]);
        for physical in out.split("\r\n").filter(|l| !l.is_empty()) {
            assert!(physical.len() <= 75, "{physical:?} is {}", physical.len());
        }
        assert!(out.contains("\r\n "), "expected a fold in {out:?}");
        let back = parse(&out);
        assert_eq!(back, vec![Prop::new("SUMMARY", "", value)]);
    }

    #[test]
    fn unfolds_lf_and_tab_continuations() {
        let props = parse("BEGIN:VTODO\nSUMMARY:Buy\n  oat\n\tmilk\nEND:VTODO\n");
        assert_eq!(props[1].value, "Buy oatmilk");
        assert_eq!(props.len(), 3);
    }

    #[test]
    fn parses_params_with_quoted_colons() {
        let p = parse("DUE;TZID=\"America/New:York\":20260701T090000\r\n");
        assert_eq!(p[0].name, "DUE");
        assert_eq!(p[0].params, ";TZID=\"America/New:York\"");
        assert_eq!(p[0].value, "20260701T090000");
    }

    #[test]
    fn text_escaping_round_trips() {
        let raw = "a,b;c\\d\nnext line";
        let escaped = escape_text(raw);
        assert_eq!(escaped, "a\\,b\\;c\\\\d\\nnext line");
        assert_eq!(unescape_text(&escaped), raw);
        assert_eq!(unescape_text("x\\Ny"), "x\ny");
    }

    #[test]
    fn split_list_respects_escaped_commas() {
        assert_eq!(split_list("a,b\\,c,d"), vec!["a", "b\\,c", "d"]);
        assert_eq!(split_list("solo"), vec!["solo"]);
    }

    #[test]
    fn master_vtodo_skips_overrides_and_nested_alarm_props() {
        let props = parse(
            "BEGIN:VCALENDAR\nBEGIN:VTODO\nUID:a\nRECURRENCE-ID:20260101\nEND:VTODO\n\
             BEGIN:VTODO\nUID:a\nBEGIN:VALARM\nTRIGGER:-PT5M\nEND:VALARM\nSUMMARY:x\nEND:VTODO\n\
             END:VCALENDAR\n",
        );
        let span = master_vtodo(&props).unwrap();
        let names: Vec<&str> = span.own.iter().map(|&i| props[i].name.as_str()).collect();
        assert_eq!(names, vec!["UID", "SUMMARY"]);
        assert_eq!(props[span.end].name, "END");
    }
}
