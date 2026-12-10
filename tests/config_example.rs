//! Keep `docs/config.example.toml` in sync with the config parser: the
//! expected values are full struct literals, so adding a `Config` field
//! fails to compile here until the example documents it.

use std::path::{Path, PathBuf};

use tuxedo::app::{Density, FilterOrder, FilterSection, GroupBy, Sort, WeekStart};
use tuxedo::config::{ArchiveAutocomplete, Config, DirConfig, StatusMarkers};
use tuxedo::hooks::HookConfig;
use tuxedo::search::SearchMode;
use tuxedo::theme::ColorMode;

const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/config.example.toml");

fn defaults() -> Config {
    Config {
        hooks: HookConfig {
            before_mutation: None,
            after_mutation: None,
        },
        theme: Some("Muted Slate".into()),
        density: Some(Density::Comfortable),
        sort: Some(Sort::Priority),
        group_by: Some(GroupBy::Auto),
        show_left: Some(true),
        show_right: Some(true),
        show_line_num: Some(true),
        show_task_count: Some(true),
        show_status_bar: Some(true),
        show_done: Some(false),
        show_future: Some(false),
        show_blocked: Some(true),
        relative_dates: Some(false),
        share_token: None,
        share_port: None,
        filters: Vec::new(),
        notes_dir: None,
        hidden_keys: Vec::new(),
        include_in_autocomplete: None,
        week_start: Some(WeekStart::Sunday),
        recurrence_builder: Some(true),
        link_templates: Vec::new(),
        mouse: Some(true),
        priorities: vec!['A', 'B', 'C'],
        complete_parent_with_subtasks: Some(false),
        track_updated: Some(false),
        status_markers: Some(StatusMarkers::Off),
        filter_order: Some(FilterOrder::Count),
        filter_sections: FilterSection::DEFAULT_ORDER.to_vec(),
        search_mode: Some(SearchMode::Fuzzy),
        color_mode: Some(ColorMode::Auto),
        date_format: Some("%Y-%m-%d".into()),
        statuses: ["backlog", "todo", "in_progress", "in_review", "done"]
            .map(String::from)
            .to_vec(),
        default_status: None,
        done_status: Some("done".into()),
        vdir: None,
        dirs: Vec::new(),
        search_parent_dirs: Some(false),
    }
}

#[test]
fn example_config_yields_documented_defaults() {
    let text = std::fs::read_to_string(EXAMPLE).expect("example config readable");
    // The loader silently falls back to the legacy reader on invalid TOML;
    // the example must be real TOML.
    text.parse::<toml_edit::DocumentMut>()
        .expect("example config is valid TOML");
    let cfg = Config::load_strict(Path::new(EXAMPLE)).expect("example config readable");
    assert_eq!(cfg, defaults());
    // `include_in_autocomplete = false` documents the default; it must not
    // mean "all archive tags".
    assert_ne!(cfg.include_in_autocomplete, Some(ArchiveAutocomplete::All));
}

#[test]
fn example_config_commented_keys_parse_when_uncommented() {
    let text = std::fs::read_to_string(EXAMPLE).expect("example config readable");
    let uncommented: String = text
        .lines()
        .map(|l| match l.strip_prefix("# ") {
            Some(rest)
                if rest.starts_with('[')
                    || rest
                        .split_once(" = ")
                        .is_some_and(|(k, _)| !k.is_empty() && !k.contains(' ')) =>
            {
                rest
            }
            _ => l,
        })
        .flat_map(|l| [l, "\n"])
        .collect();
    let dir = std::env::temp_dir().join(format!("tuxedo-config-example-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("config.toml");
    uncommented
        .parse::<toml_edit::DocumentMut>()
        .expect("uncommented example is valid TOML");
    std::fs::write(&path, uncommented).expect("write temp config");
    let cfg = Config::load_strict(&path).expect("uncommented example readable");
    std::fs::remove_dir_all(&dir).ok();

    let expected = Config {
        hooks: HookConfig {
            before_mutation: Some(PathBuf::from(
                "/home/me/.config/tuxedo/hooks/before-mutation",
            )),
            after_mutation: Some(PathBuf::from(
                "/home/me/.config/tuxedo/hooks/after-mutation",
            )),
        },
        share_token: Some("0".repeat(64)),
        share_port: Some(8080),
        filters: vec![("work".into(), "+work".into())],
        notes_dir: Some("~/notes".into()),
        default_status: Some("backlog".into()),
        vdir: Some("~/.local/share/tasks/personal".into()),
        link_templates: vec![(
            "github".into(),
            "https://github.com/webstonehq/tuxedo/issues/{}".into(),
        )],
        dirs: vec![DirConfig {
            path: "~/code/project_a".into(),
            link_templates: vec![
                (
                    "github".into(),
                    "https://github.com/org/project_a/issues/{}".into(),
                ),
                ("jira".into(), "https://jira.example.com/browse/{}".into()),
            ],
        }],
        ..defaults()
    };
    assert_eq!(cfg, expected);
}
