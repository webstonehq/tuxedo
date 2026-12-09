//! Resolving the link `Ctrl-O` opens for a task.
//!
//! A task's link is the first of these, in token order:
//! - a bare `http://` / `https://` URL token,
//! - a `link:<url>` tag,
//! - a `<key>:<value>` tag whose key has a `link.<key> = <template>` entry in
//!   `config.toml`; `{}` in the template is replaced by the value.

/// Tag key the `#` prompt writes (`github:123`).
pub const GITHUB_KEY: &str = "github";

/// Placeholder a `link.<key>` template must contain.
pub const PLACEHOLDER: &str = "{}";

pub fn is_url(token: &str) -> bool {
    token.starts_with("http://") || token.starts_with("https://")
}

/// Substitute `value` for every `{}` in `template`.
pub fn expand(template: &str, value: &str) -> String {
    template.replace(PLACEHOLDER, value)
}

/// The URL `Ctrl-O` should open for the task line `raw`, or `None` when no
/// token qualifies. `templates` are the `(key, template)` pairs from config.
pub fn find(raw: &str, templates: &[(String, String)]) -> Option<String> {
    raw.split_whitespace().find_map(|token| {
        if is_url(token) {
            return Some(token.to_string());
        }
        let (key, value) = token.split_once(':')?;
        if value.is_empty() {
            return None;
        }
        if key == "link" {
            return Some(value.to_string());
        }
        templates
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, template)| expand(template, value))
    })
}

/// True when `raw` carries a non-empty `<key>:<value>` tag. Used to hint at
/// the missing `link.<key>` template when [`find`] comes up empty.
pub fn has_tag(raw: &str, key: &str) -> bool {
    raw.split_whitespace().any(|token| {
        token
            .split_once(':')
            .is_some_and(|(k, v)| k == key && !v.is_empty())
    })
}

/// Normalize what the user typed into the `#` prompt to a bare issue
/// number: surrounding whitespace and one leading `#` are dropped, and the
/// rest must be ASCII digits. `None` for anything else, including empty input.
pub fn issue_number(input: &str) -> Option<&str> {
    let s = input.trim();
    let s = s.strip_prefix('#').unwrap_or(s);
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github() -> Vec<(String, String)> {
        vec![(
            "github".to_string(),
            "https://github.com/webstonehq/tuxedo/issues/{}".to_string(),
        )]
    }

    #[test]
    fn expand_replaces_every_placeholder() {
        assert_eq!(
            expand("https://x.atlassian.net/browse/{}", "OPS-12"),
            "https://x.atlassian.net/browse/OPS-12"
        );
        assert_eq!(expand("https://h/{}?ref={}", "7"), "https://h/7?ref=7");
    }

    #[test]
    fn templated_key_expands_to_url() {
        assert_eq!(
            find("fix crash github:123 +tuxedo", &github()).as_deref(),
            Some("https://github.com/webstonehq/tuxedo/issues/123")
        );
    }

    #[test]
    fn link_tag_opens_verbatim() {
        assert_eq!(
            find("read link:https://example.com/a?b=c", &[]).as_deref(),
            Some("https://example.com/a?b=c")
        );
    }

    #[test]
    fn first_link_in_token_order_wins() {
        let raw = "x github:5 see https://a.example link:https://b.example";
        assert_eq!(
            find(raw, &github()).as_deref(),
            Some("https://github.com/webstonehq/tuxedo/issues/5")
        );
        let raw = "x https://a.example github:5 link:https://b.example";
        assert_eq!(find(raw, &github()).as_deref(), Some("https://a.example"));
        let raw = "x link:https://b.example github:5 https://a.example";
        assert_eq!(find(raw, &github()).as_deref(), Some("https://b.example"));
    }

    #[test]
    fn unconfigured_keys_and_empty_values_are_skipped() {
        // `github:` has no template, `link:` is empty, `jira:` is unknown:
        // the bare URL after them is the first openable token.
        let raw = "x github:5 link: jira:OPS-1 https://a.example";
        assert_eq!(find(raw, &[]).as_deref(), Some("https://a.example"));
        assert_eq!(find("x github:5 due:2026-01-01", &[]), None);
    }

    #[test]
    fn has_tag_requires_matching_key_and_value() {
        assert!(has_tag("x github:5", GITHUB_KEY));
        assert!(!has_tag("x github:", GITHUB_KEY));
        assert!(!has_tag("x mygithub:5", GITHUB_KEY));
    }

    #[test]
    fn issue_number_accepts_digits_with_optional_hash() {
        assert_eq!(issue_number("123"), Some("123"));
        assert_eq!(issue_number("  #123 "), Some("123"));
    }

    #[test]
    fn issue_number_rejects_empty_and_non_digits() {
        for bad in ["", "   ", "#", "##1", "1 2", "12a", "-1", "#abc"] {
            assert_eq!(issue_number(bad), None, "{bad:?} must be rejected");
        }
    }
}
