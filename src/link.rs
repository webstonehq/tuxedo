//! Resolving the links `Ctrl-O` offers for a task.
//!
//! A task's links are these tokens, in token order:
//! - a bare `http://` / `https://` URL token,
//! - a `link:<url>` tag whose value is an `http://`, `https://` or `mailto:`
//!   URL,
//! - a `<key>:<value>` tag whose key has a `link.<key> = <template>` entry in
//!   `config.toml`, or in the `[dir."<path>"]` table covering the todo file;
//!   `{}` in the template is replaced by the percent-encoded value.
//!
//! Task text is untrusted (it may come from a synced or shared file) and the
//! result goes to the system opener, which launches apps and runs scripts
//! for paths and `file:` URLs. So a `link:` value must be a web or mail URL,
//! a templated value can't change the template's scheme, host or path
//! structure, and nothing starting with `-` (an opener option) or carrying
//! control characters is ever opened. Refused tokens are reported by
//! [`refusal`].

/// Tag key the `#` prompt writes (`github:123`).
pub const GITHUB_KEY: &str = "github";

/// Placeholder a `link.<key>` template must contain.
pub const PLACEHOLDER: &str = "{}";

pub fn is_url(token: &str) -> bool {
    token.starts_with("http://") || token.starts_with("https://")
}

/// Substitute `value`, percent-encoded, for every `{}` in `template`. The
/// template comes from the user's config; the value from task text, so every
/// byte outside the URL-unreserved set (`A-Z a-z 0-9 - . _ ~`) is encoded:
/// a value can't add a `/`, `?`, `#`, `@` or `:` to the URL.
pub fn expand(template: &str, value: &str) -> String {
    template.replace(PLACEHOLDER, &percent_encode(value))
}

fn percent_encode(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Schemes a `link:` tag may open.
const LINK_SCHEMES: [&str; 3] = ["http://", "https://", "mailto:"];

/// One openable link on a task line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The token as written on the line (`github:5`, `link:…`, or the URL).
    pub label: String,
    /// The URL handed to the system opener.
    pub url: String,
}

/// Every link on the task line `raw`, in token order. A URL reached by more
/// than one token is listed once, under its first token. `templates` are the
/// `(key, template)` pairs from config.
pub fn all(raw: &str, templates: &[(String, String)]) -> Vec<Link> {
    let mut links: Vec<Link> = Vec::new();
    for token in raw.split_whitespace() {
        let Some(Ok(url)) = resolve(token, templates) else {
            continue;
        };
        if links.iter().all(|l| l.url != url) {
            links.push(Link {
                label: token.to_string(),
                url,
            });
        }
    }
    links
}

/// Why the first link-like token on `raw` that [`all`] skipped was refused,
/// ready to flash; `None` when nothing was refused.
pub fn refusal(raw: &str, templates: &[(String, String)]) -> Option<String> {
    raw.split_whitespace()
        .find_map(|token| resolve(token, templates)?.err())
}

/// The URL `token` opens: `None` when it isn't a link, `Err` with a
/// flashable reason when it is one tuxedo refuses to open.
fn resolve(token: &str, templates: &[(String, String)]) -> Option<Result<String, String>> {
    let url = if is_url(token) {
        token.to_string()
    } else {
        let (key, value) = token.split_once(':')?;
        if value.is_empty() {
            return None;
        }
        if key == "link" {
            let allowed = LINK_SCHEMES.iter().any(|scheme| {
                value
                    .get(..scheme.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(scheme))
            });
            if !allowed {
                return Some(Err(format!(
                    "refusing {}: link: only opens http://, https:// and mailto: URLs",
                    token.escape_debug()
                )));
            }
            value.to_string()
        } else {
            let (_, template) = templates.iter().find(|(k, _)| k == key)?;
            expand(template, value)
        }
    };
    if url.starts_with('-') {
        return Some(Err(format!(
            "refusing {}: a link can't start with '-'",
            token.escape_debug()
        )));
    }
    if url.chars().any(char::is_control) {
        return Some(Err(format!(
            "refusing {}: control characters in link",
            token.escape_debug()
        )));
    }
    Some(Ok(url))
}

/// True when `raw` carries a non-empty `<key>:<value>` tag. Used to hint at
/// the missing `link.<key>` template when [`all`] comes up empty.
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

    fn urls(raw: &str, templates: &[(String, String)]) -> Vec<String> {
        all(raw, templates).into_iter().map(|l| l.url).collect()
    }

    #[test]
    fn templated_key_expands_to_url() {
        assert_eq!(
            all("fix crash github:123 +tuxedo", &github()),
            [Link {
                label: "github:123".into(),
                url: "https://github.com/webstonehq/tuxedo/issues/123".into(),
            }]
        );
    }

    #[test]
    fn link_tag_opens_verbatim() {
        assert_eq!(
            all("read link:https://example.com/a?b=c", &[]),
            [Link {
                label: "link:https://example.com/a?b=c".into(),
                url: "https://example.com/a?b=c".into(),
            }]
        );
    }

    #[test]
    fn links_keep_token_order() {
        let raw = "x github:5 see https://a.example link:https://b.example";
        assert_eq!(
            urls(raw, &github()),
            [
                "https://github.com/webstonehq/tuxedo/issues/5",
                "https://a.example",
                "https://b.example",
            ]
        );
        let raw = "x link:https://b.example github:5 https://a.example";
        assert_eq!(
            urls(raw, &github()),
            [
                "https://b.example",
                "https://github.com/webstonehq/tuxedo/issues/5",
                "https://a.example",
            ]
        );
    }

    #[test]
    fn duplicate_urls_are_listed_once_under_the_first_token() {
        let raw = "x link:https://a.example https://a.example github:5 github:5";
        let links = all(raw, &github());
        let labels: Vec<&str> = links.iter().map(|l| l.label.as_str()).collect();
        assert_eq!(labels, ["link:https://a.example", "github:5"]);
    }

    #[test]
    fn unconfigured_keys_and_empty_values_are_skipped() {
        // `github:` has no template, `link:` is empty, `jira:` is unknown:
        // only the bare URL after them is openable.
        let raw = "x github:5 link: jira:OPS-1 https://a.example";
        assert_eq!(urls(raw, &[]), ["https://a.example"]);
        assert!(all("x github:5 due:2026-01-01", &[]).is_empty());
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

    #[test]
    fn template_value_is_percent_encoded() {
        assert_eq!(
            expand("https://h/browse/{}", "a/b?c#d@e:f%g"),
            "https://h/browse/a%2Fb%3Fc%23d%40e%3Af%25g"
        );
        assert_eq!(expand("https://h/{}", "é"), "https://h/%C3%A9");
        // `@evil.example` can't move the host either.
        let t = vec![("j".to_string(), "https://jira{}/x".to_string())];
        assert_eq!(
            urls("x j:@evil.example", &t),
            ["https://jira%40evil.example/x"]
        );
    }

    #[test]
    fn link_tag_accepts_web_and_mail_urls_only() {
        assert_eq!(
            urls("x link:HTTPS://a.example link:mailto:me@a.example", &[]),
            ["HTTPS://a.example", "mailto:me@a.example"]
        );
        for bad in [
            "link:/Applications/Calculator.app",
            "link:file:///tmp/run.command",
            "link:C:\\evil.exe",
            "link:javascript:alert(1)",
            "link:ftp://a.example",
        ] {
            assert!(all(bad, &[]).is_empty(), "{bad} must not open");
            let msg = refusal(bad, &[]).expect("refused");
            assert!(msg.contains("only opens http://"), "{msg}");
        }
    }

    #[test]
    fn option_like_and_control_char_links_are_refused() {
        let t = vec![("k".to_string(), "{}".to_string())];
        assert!(all("x k:-psn", &t).is_empty());
        assert!(refusal("x k:-psn", &t).expect("refused").contains("'-'"));
        let raw = "x https://a.example/\u{7}b";
        assert!(all(raw, &[]).is_empty());
        assert!(refusal(raw, &[]).expect("refused").contains("control"));
    }

    #[test]
    fn refusal_is_none_for_openable_and_non_link_tokens() {
        assert_eq!(
            refusal("x https://a.example due:2026-01-01 github:5", &[]),
            None
        );
        // A refused token doesn't hide the valid links next to it.
        assert_eq!(
            urls("link:/bin/sh https://a.example", &[]),
            ["https://a.example"]
        );
    }
}
