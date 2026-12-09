use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::Filter;
use crate::theme::{InkStyle, Theme};

/// Build the human-readable filter chip shown in the header. Project,
/// context, status, due date, and search combine as AND'd filters, so every
/// active one must appear in the label; several projects (or contexts, or
/// statuses) are alternatives and join with `|`. `show_day` renders the due date the way
/// task rows do. `None` when no filter is active.
pub fn filter_label(filter: &Filter, show_day: impl Fn(&str) -> String) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let any_of = |sigil: &str, names: &[String]| {
        names
            .iter()
            .map(|n| format!("{sigil}{n}"))
            .collect::<Vec<_>>()
            .join("|")
    };
    if !filter.projects.is_empty() {
        parts.push(any_of("+", &filter.projects));
    }
    if !filter.contexts.is_empty() {
        parts.push(any_of("@", &filter.contexts));
    }
    if !filter.statuses.is_empty() {
        parts.push(any_of("status:", &filter.statuses));
    }
    if let Some(d) = &filter.due {
        parts.push(format!("due:{}", show_day(d)));
    }
    if !filter.search.is_empty() {
        parts.push(format!("/{}", filter.search));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Inputs for the top-of-screen header bar. Grouped into a struct so call
/// sites pass labelled fields instead of positional `&str` args (which were
/// trivially swappable — `title` and `file` have the same type).
pub struct HeaderProps<'a> {
    pub title: Option<&'a str>,
    // pub file: &'a str,
    pub count: usize,
    pub sort: &'a str,
    pub filter: Option<&'a str>,
}

pub fn render(frame: &mut Frame, area: Rect, theme: &Theme, props: HeaderProps<'_>) {
    // Mini cell-bowtie at one-row scale: two triangles flanking a block
    // cursor knot. Same body+knot+body structure and palette as the larger
    // mark used in the empty state and help overlay.
    let mut spans: Vec<Span> = vec![
        Span::raw(" "),
        Span::styled("▶", Style::default().ink(theme.header_logo())),
        Span::styled("▮", Style::default().ink(theme.header_logo_knot())),
        Span::styled("◀", Style::default().ink(theme.header_logo())),
        Span::raw(" "),
    ];
    if let Some(t) = props.title {
        spans.push(Span::styled(
            t.to_string(),
            Style::default().ink(theme.fg).add_modifier(Modifier::BOLD),
        ));
        // spans.push(Span::styled("  •  ", Style::default().ink(theme.dim)),);
    }
    spans.extend([
        // Span::styled(props.file.to_string(), Style::default().ink(theme.dim)),
        Span::styled("  •  ", Style::default().ink(theme.dim)),
        Span::styled(
            format!("{} tasks", props.count),
            Style::default().ink(theme.dim),
        ),
        Span::styled("  •  ", Style::default().ink(theme.dim)),
        Span::styled(
            format!("sort:{}", props.sort),
            Style::default().ink(theme.header_sort()),
        ),
    ]);
    if let Some(f) = props.filter {
        spans.push(Span::raw("   "));
        spans.push(Span::styled(
            format!("filter:{}", f),
            Style::default().ink(theme.context),
        ));
    }
    let line = Line::from(spans).style(Style::default().bg(theme.panel.color));
    let para = Paragraph::new(line).style(Style::default().bg(theme.panel.color));
    frame.render_widget(para, area);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(project: Option<&str>, context: Option<&str>, search: &str) -> Filter {
        Filter {
            projects: project.into_iter().map(String::from).collect(),
            contexts: context.into_iter().map(String::from).collect(),
            search: search.to_string(),
            ..Filter::default()
        }
    }

    fn label(f: &Filter) -> Option<String> {
        filter_label(f, |d| d.to_string())
    }

    #[test]
    fn no_active_filter_has_no_label() {
        assert_eq!(label(&filter(None, None, "")), None);
    }

    #[test]
    fn single_project_shows_just_the_project() {
        assert_eq!(
            label(&filter(Some("shop"), None, "")),
            Some("+shop".to_string())
        );
    }

    #[test]
    fn single_context_shows_just_the_context() {
        assert_eq!(
            label(&filter(None, Some("home"), "")),
            Some("@home".to_string())
        );
    }

    #[test]
    fn project_and_context_together_show_both() {
        assert_eq!(
            label(&filter(Some("shop"), Some("home"), "")),
            Some("+shop @home".to_string())
        );
    }

    #[test]
    fn project_context_and_search_all_show_together() {
        assert_eq!(
            label(&filter(Some("shop"), Some("home"), "milk")),
            Some("+shop @home /milk".to_string())
        );
    }

    #[test]
    fn several_projects_and_contexts_all_show() {
        let f = Filter {
            projects: vec!["shop".into(), "work".into()],
            contexts: vec!["home".into(), "pc".into()],
            ..Filter::default()
        };
        assert_eq!(label(&f), Some("+shop|+work @home|@pc".to_string()));
    }

    #[test]
    fn due_filter_shows_between_tags_and_search_in_display_form() {
        let mut f = filter(Some("shop"), None, "milk");
        f.due = Some("2026-05-06".into());
        assert_eq!(label(&f), Some("+shop due:2026-05-06 /milk".to_string()));
        assert_eq!(
            filter_label(&f, |d| crate::config::display_date(d, Some("%d.%m.%Y"))
                .into_owned()),
            Some("+shop due:06.05.2026 /milk".to_string())
        );
    }

    #[test]
    fn statuses_show_as_alternatives_before_the_due_date() {
        let mut f = filter(Some("shop"), None, "");
        f.statuses = vec!["todo".into(), "in_review".into()];
        f.due = Some("2026-05-06".into());
        assert_eq!(
            label(&f),
            Some("+shop status:todo|status:in_review due:2026-05-06".to_string())
        );
    }
}
