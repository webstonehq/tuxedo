//! Subtasks (#37): `N` adds a `p:` child, the list nests children under
//! their parent, `za` folds them, and `complete_parent_with_subtasks`.
#![allow(clippy::unwrap_used)]

use super::test_support::{build_app, build_app_with_config};
use super::*;
use ratatui::{Terminal, backend::TestBackend};

fn raws(app: &App) -> Vec<&str> {
    app.visible_indices()
        .iter()
        .map(|&i| app.tasks()[i].raw.as_str())
        .collect()
}

fn depths(app: &App) -> Vec<usize> {
    app.visible_tree().iter().map(|t| t.depth).collect()
}

fn file_order(raw: &str) -> App {
    let mut app = build_app(raw);
    app.prefs.sort = Sort::File;
    app.recompute_visible();
    app
}

fn add_subtask(app: &mut App, parent: usize, text: &str) -> AddOutcome {
    let parent_raw = app.tasks()[parent].raw.clone();
    app.selection.enter_add_subtask(parent, parent_raw);
    app.draft_set(text.into());
    let outcome = app.add_from_draft();
    app.selection.exit_edit();
    outcome
}

#[test]
fn add_subtask_assigns_parent_id_links_child_and_undoes_in_one_step() {
    let mut app = file_order("ship\nother id:1\n");
    assert_eq!(add_subtask(&mut app, 0, "docs"), AddOutcome::Saved);
    assert_eq!(app.tasks()[0].raw, "ship id:2");
    assert_eq!(app.tasks()[2].raw, "2026-05-06 docs p:2");
    assert_eq!(app.flash_active(), Some("added subtask (parent id:2)"));
    assert_eq!(
        raws(&app),
        ["ship id:2", "2026-05-06 docs p:2", "other id:1"]
    );
    assert_eq!(app.cur_abs(), Some(2), "cursor follows the new subtask");

    assert_eq!(add_subtask(&mut app, 0, "tag"), AddOutcome::Saved);
    assert_eq!(app.flash_active(), Some("added subtask"));
    assert_eq!(app.tasks()[3].raw, "2026-05-06 tag p:2");

    app.undo();
    app.undo();
    assert_eq!(app.tasks().len(), 2);
    assert_eq!(app.tasks()[0].raw, "ship");
}

#[test]
fn subtasks_nest_under_parent_in_sort_order_keeping_its_place() {
    let raw = "(C) ship id:1\n(A) unrelated\n(B) docs p:1\n(A) tag p:1\n(B) other\n";
    let mut app = build_app(raw);
    app.prefs.group_by = GroupBy::None;
    app.recompute_visible();
    assert_eq!(
        raws(&app),
        [
            "(A) unrelated",
            "(B) other",
            "(C) ship id:1",
            "(A) tag p:1",
            "(B) docs p:1",
        ]
    );
    assert_eq!(depths(&app), [0, 0, 0, 1, 1]);
    assert_eq!(app.visible_tree()[3].parent, Some(0));
    assert_eq!(app.visible_tree()[2].subtasks, 2);
}

#[test]
fn subtasks_stay_in_their_parents_group() {
    let raw = "(C) ship id:1\n(A) unrelated\n(B) docs p:1\n(A) tag p:1\n";
    let mut app = build_app(raw);
    app.prefs.group_by = GroupBy::Priority;
    app.recompute_visible();
    assert_eq!(
        raws(&app),
        [
            "(A) unrelated",
            "(C) ship id:1",
            "(A) tag p:1",
            "(B) docs p:1"
        ]
    );
    let c = GroupKey::ListPriority(Some('C'));
    assert_eq!(app.visible_groups()[1..], [c.clone(), c.clone(), c]);
}

#[test]
fn nested_subtasks_indent_deeper() {
    let app = file_order("root id:1\nmid id:2 p:1\nleaf p:2\n");
    assert_eq!(depths(&app), [0, 1, 2]);
    assert_eq!(app.visible_tree()[0].subtasks, 2);
}

#[test]
fn cycles_and_missing_parents_fall_back_to_top_level() {
    let app = file_order("a id:1 p:2\nb id:2 p:1\nc p:1\nd p:9\ne id:5 p:5\n");
    assert_eq!(
        raws(&app),
        ["a id:1 p:2", "c p:1", "b id:2 p:1", "d p:9", "e id:5 p:5"]
    );
    assert_eq!(depths(&app), [0, 1, 0, 0, 0]);
}

#[test]
fn hidden_parent_leaves_subtasks_top_level() {
    let mut app = file_order("x 2026-05-01 ship id:1\ndocs p:1\nother\n");
    assert_eq!(depths(&app), [0, 0]);
    app.prefs.show_done = true;
    app.recompute_visible();
    assert_eq!(depths(&app), [0, 1, 0]);
}

#[test]
fn za_folds_and_unfolds_subtasks_from_parent_or_child() {
    let mut app = file_order("ship id:1\ndocs p:1\ntag p:1\nother\n");
    app.cursor = 1; // on a subtask: folds its parent
    app.toggle_group();
    assert_eq!(raws(&app), ["ship id:1", "other"]);
    assert!(app.visible_tree()[0].folded);
    assert_eq!(app.visible_tree()[0].subtasks, 2);
    assert_eq!(app.cursor, 0, "cursor parks on the folded parent");

    // Edits that shift lines keep the fold (keyed by id).
    app.cursor = 1;
    app.draft_set("new".into());
    app.add_from_draft();
    assert_eq!(raws(&app), ["ship id:1", "other", "2026-05-06 new"]);

    app.cursor = 0;
    app.toggle_group();
    assert_eq!(raws(&app)[..3], ["ship id:1", "docs p:1", "tag p:1"]);
    assert!(!app.visible_tree()[0].folded);
}

#[test]
fn za_fold_drops_hidden_subtasks_from_selection() {
    let mut app = file_order("ship id:1\ndocs p:1\nother\n");
    app.selection.toggle(1);
    app.toggle_group();
    assert!(app.selection.is_empty());
    assert_eq!(app.flash_active(), Some("deselected 1 hidden task"));
}

#[test]
fn za_outside_a_subtask_tree_still_folds_the_group() {
    let mut app = build_app("(A) ship id:1\n(A) docs p:1\n(B) other\n");
    app.cursor = 2;
    app.toggle_group();
    assert!(app.is_collapsed(&GroupKey::ListPriority(Some('B'))));
}

#[test]
fn adding_a_subtask_unfolds_its_parent() {
    let mut app = file_order("ship id:1\ndocs p:1\n");
    app.toggle_group();
    assert_eq!(raws(&app), ["ship id:1"]);
    add_subtask(&mut app, 0, "tag");
    assert_eq!(raws(&app).len(), 3);
}

#[test]
fn moving_a_task_steps_over_sibling_subtrees() {
    let mut app = file_order("a id:1\nb\nc p:1\nd p:1\n");
    assert_eq!(raws(&app), ["a id:1", "c p:1", "d p:1", "b"]);
    app.move_tasks(true);
    assert_eq!(raws(&app), ["b", "a id:1", "c p:1", "d p:1"]);
    assert_eq!(app.cur_abs(), Some(1));

    app.cursor = 2; // c: swaps with its sibling d only
    app.move_tasks(true);
    assert_eq!(raws(&app), ["b", "a id:1", "d p:1", "c p:1"]);
    app.move_tasks(true);
    assert_eq!(app.flash_active(), Some("edge of list"));
}

#[test]
fn completing_last_subtask_completes_parent_when_configured() {
    let cfg = crate::config::Config {
        complete_parent_with_subtasks: Some(true),
        ..Default::default()
    };
    let mut app = build_app_with_config("ship id:1\ndocs p:1\n", cfg);
    app.toggle_complete(1);
    assert!(app.tasks()[0].done && app.tasks()[1].done);
    assert_eq!(app.flash_active(), Some("completed (+parent)"));
    app.undo();
    assert!(!app.tasks()[0].done && !app.tasks()[1].done);

    let mut app = build_app("ship id:1\ndocs p:1\n");
    app.toggle_complete(1);
    assert!(!app.tasks()[0].done);
    assert_eq!(app.flash_active(), Some("completed"));
}

#[test]
fn list_renders_tree_glyph_and_fold_marker() {
    let mut app = file_order("ship id:1\ndocs p:1\nother\n");
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    let screen = render(&app, 60, 12);
    assert!(screen.contains("└     docs p:1"), "{screen}");
    app.toggle_group();
    let screen = render(&app, 60, 12);
    assert!(screen.contains("ship id:1 [+1]"), "{screen}");
}

#[test]
fn subtask_folds_and_group_folds_coexist() {
    let raw = "(A) ship id:1\n(A) docs p:1\n(A) lone\n(B) other\n";
    let mut app = build_app(raw);
    app.prefs.group_by = GroupBy::Priority;
    app.recompute_visible();
    let a = GroupKey::ListPriority(Some('A'));
    let b = GroupKey::ListPriority(Some('B'));

    // Fold ship's subtasks, then group B.
    app.cursor = 0;
    app.toggle_group();
    app.cursor = 2; // other
    app.toggle_group();
    assert_eq!(
        app.rows(),
        [Row::Task(0), Row::Task(2), Row::Folded(b.clone())]
    );
    assert!(app.visible_tree()[0].folded);

    // Folding group A from a task outside the tree hides the folded parent
    // too; unfolding it brings the parent back still folded.
    app.cursor = 1; // lone
    app.toggle_group();
    assert_eq!(app.rows(), [Row::Folded(a.clone()), Row::Folded(b.clone())]);
    app.cursor = 0;
    app.toggle_group();
    assert!(!app.is_collapsed(&a));
    assert_eq!(
        app.rows(),
        [Row::Task(0), Row::Task(2), Row::Folded(b.clone())]
    );

    // Unfolding the subtasks leaves group B folded.
    app.cursor = 0;
    app.toggle_group();
    assert_eq!(
        app.rows(),
        [
            Row::Task(0),
            Row::Task(1),
            Row::Task(2),
            Row::Folded(b.clone())
        ]
    );
    assert!(app.is_collapsed(&b));
}

#[test]
fn due_filter_nests_only_matching_subtasks() {
    let mut app = file_order("ship id:1 due:2026-05-07\ndocs p:1 due:2026-05-07\ntag p:1\n");
    app.filter.due = Some("2026-05-07".into());
    app.recompute_visible();
    assert_eq!(
        raws(&app),
        ["ship id:1 due:2026-05-07", "docs p:1 due:2026-05-07"]
    );
    assert_eq!(depths(&app), [0, 1]);
    assert_eq!(app.visible_tree()[0].subtasks, 1);
}

#[test]
fn visual_complete_cascades_to_the_parent_in_one_undo_step() {
    let cfg = crate::config::Config {
        complete_parent_with_subtasks: Some(true),
        ..Default::default()
    };
    let mut app = build_app_with_config("ship id:1\ndocs p:1\ntag p:1\n", cfg);
    app.mode = Mode::Visual;
    app.selection.toggle(1);
    app.selection.toggle(2);
    app.complete_selected();
    assert!(app.tasks().iter().all(|t| t.done));
    assert_eq!(app.flash_active(), Some("completed 2 (+parent)"));
    app.undo();
    assert!(app.tasks().iter().all(|t| !t.done));
}

fn render(app: &App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}
