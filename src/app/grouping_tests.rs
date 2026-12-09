//! Grouping (`group_by`, DONE group), `za` folding, header visibility while
//! scrolling (#177) and selection remapping after storage shifts.
#![allow(clippy::unwrap_used)]

use super::test_support::build_app;
use super::*;
use ratatui::{Terminal, backend::TestBackend};

fn raws(app: &App) -> Vec<&str> {
    app.visible_indices()
        .iter()
        .map(|&i| app.tasks()[i].raw.as_str())
        .collect()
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

fn press_za(app: &mut App) {
    app.toggle_group();
}

#[test]
fn done_tasks_form_a_trailing_group_only_when_grouped() {
    let raw = "x 2026-05-01 (A) shipped\n(B) later\n(A) first\nplain\n";
    let mut app = build_app(raw);
    app.prefs.show_done = true;
    app.recompute_visible();
    assert_eq!(
        raws(&app),
        [
            "(A) first",
            "(B) later",
            "plain",
            "x 2026-05-01 (A) shipped"
        ]
    );
    assert_eq!(app.visible_groups().last(), Some(&GroupKey::Done));

    // Ungrouped (file order) keeps done tasks where they are.
    app.prefs.sort = Sort::File;
    app.recompute_visible();
    assert_eq!(app.visible_indices(), [0, 1, 2, 3]);
    assert!(app.visible_groups().iter().all(|g| *g == GroupKey::None));
}

#[test]
fn group_by_regroups_without_changing_member_order() {
    let raw = "(B) b-late due:2026-05-20\n(A) a-late due:2026-05-21\n(B) b-soon due:2026-05-07\n(A) a-soon due:2026-05-08\n";
    let mut app = build_app(raw);
    app.prefs.sort = Sort::Due;
    app.prefs.group_by = GroupBy::Priority;
    app.recompute_visible();
    // Grouped by priority, ordered by due date inside each group.
    assert_eq!(
        raws(&app),
        [
            "(A) a-soon due:2026-05-08",
            "(A) a-late due:2026-05-21",
            "(B) b-soon due:2026-05-07",
            "(B) b-late due:2026-05-20",
        ]
    );
    app.prefs.group_by = GroupBy::None;
    app.recompute_visible();
    assert!(app.visible_groups().iter().all(|g| *g == GroupKey::None));
    // Storage is untouched by grouping.
    assert_eq!(app.tasks()[0].raw, "(B) b-late due:2026-05-20");
}

#[test]
fn grouping_picker_applies_persists_and_cancels() {
    let mut app = build_app("(A) a\nb\n");
    app.enter_pick_grouping();
    assert_eq!(app.mode, Mode::PickGrouping);
    app.pick_grouping_step(true); // auto -> none
    app.pick_grouping_cancel();
    assert_eq!(app.prefs.group_by, GroupBy::Auto);
    assert_eq!(app.mode, Mode::Normal);

    app.enter_pick_grouping();
    app.pick_grouping_step(false); // auto -> status (wraps)
    app.pick_grouping_accept();
    assert_eq!(app.prefs.group_by, GroupBy::Status);
    let saved = crate::config::Config::load_from(app.config_path.as_ref().unwrap());
    assert_eq!(saved.group_by, Some(GroupBy::Status));
}

#[test]
fn za_folds_the_cursor_group_into_one_row_and_unfolds_it() {
    let mut app = build_app("(A) a1\n(A) a2\n(B) b1\n");
    assert_eq!(app.rows().len(), 3);
    app.cursor = 1; // on a2
    press_za(&mut app);
    let folded = Row::Folded(GroupKey::ListPriority(Some('A')));
    assert_eq!(app.rows(), [folded.clone(), Row::Task(2)]);
    assert_eq!(app.cursor, 0, "cursor parks on the folded row");
    assert_eq!(app.cur_abs(), None);
    // Counts still include folded tasks.
    assert_eq!(app.visible_indices().len(), 3);

    // j/k step over the fold as a single row.
    app.cursor = 1;
    assert_eq!(app.cur_abs(), Some(2));

    app.cursor = 0;
    press_za(&mut app);
    assert_eq!(app.rows(), [Row::Task(0), Row::Task(1), Row::Task(2)]);
    assert_eq!(app.cur_abs(), Some(0), "unfolding lands on the first task");
}

#[test]
fn folded_group_renders_marker_only_on_that_header() {
    let mut app = build_app("(A) a1\n(A) a2\n(B) b1\n");
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    let text = render(&app, 100, 12);
    assert!(!text.contains("[+]") && !text.contains("[-]"), "{text}");

    press_za(&mut app);
    let text = render(&app, 100, 12);
    let marked: Vec<&str> = text.lines().filter(|l| l.contains("[+]")).collect();
    assert_eq!(marked.len(), 1, "{text}");
    assert!(marked[0].contains("PRIORITY A") && marked[0].contains("2 hidden"));
    assert!(!text.contains("a1") && !text.contains("a2"));
    assert!(text.contains("b1"));
}

#[test]
fn za_on_an_ungrouped_list_changes_nothing() {
    let mut app = build_app("a\nb\n");
    app.prefs.sort = Sort::File;
    app.recompute_visible();
    press_za(&mut app);
    assert_eq!(app.rows(), [Row::Task(0), Row::Task(1)]);
    assert!(app.flash_active().is_some());
}

#[test]
fn folding_deselects_the_tasks_it_hides() {
    let mut app = build_app("(A) a1\n(A) a2\n(B) b1\n");
    app.mode = Mode::Visual;
    app.selection.toggle(0);
    app.selection.toggle(2);
    app.cursor = 0;
    press_za(&mut app);
    assert!(!app.selection.is_selected(0));
    assert!(app.selection.is_selected(2));
}

#[test]
fn changing_the_grouping_drops_folds() {
    let mut app = build_app("(A) a due:2026-05-07\n(B) b\n");
    press_za(&mut app);
    assert!(matches!(app.rows()[0], Row::Folded(_)));
    app.cycle_sort(); // priority -> due: different groups
    assert!(app.rows().iter().all(|r| matches!(r, Row::Task(_))));
}

#[test]
fn moving_a_task_never_crosses_into_another_group() {
    // Sorted by file order but grouped by priority: the two tasks are
    // neighbours on screen yet in different groups.
    let mut app = build_app("(A) a\n(B) b\n");
    app.prefs.sort = Sort::File;
    app.prefs.group_by = GroupBy::Priority;
    app.recompute_visible();
    app.cursor = 0;
    app.move_tasks(true);
    assert_eq!(app.tasks()[0].raw, "(A) a");
}

/// Walk the cursor from the bottom row up to `target`, rendering each step
/// like the event loop does so the scroll offset carries over.
fn walk_up_to(app: &mut App, target: usize) -> String {
    app.cursor = app.rows().len() - 1;
    let mut text = render(app, 80, 10);
    while app.cursor > target {
        app.cursor -= 1;
        text = render(app, 80, 10);
    }
    text
}

#[test]
fn moving_up_to_a_groups_first_task_keeps_its_header_visible() {
    let mut raw = String::from(
        "(A) a-only
",
    );
    raw.extend((0..20).map(|i| format!("(B) b{i}\n")));
    let mut app = build_app(&raw);
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    app.prefs.density = Density::Compact;
    app.recompute_visible();
    let text = walk_up_to(&mut app, 1); // first B task
    assert!(text.contains("b0"), "{text}");
    assert!(text.contains("PRIORITY B"), "{text}");
}

#[test]
fn archive_moving_up_to_a_dates_first_task_keeps_its_header_visible() {
    let mut app = build_app("a\n");
    let mut done = String::from("x 2026-05-02 2026-04-01 newest\n");
    done.extend((0..20).map(|i| format!("x 2026-05-01 2026-04-01 older{i}\n")));
    let path = app.archive().path().to_path_buf();
    app.store.archive =
        crate::app::Archive::for_test(crate::todo::parse_file(&done), String::new(), path);
    app.prefs.layout.left = false;
    app.prefs.layout.right = false;
    app.prefs.density = Density::Compact;
    app.set_view(View::Archive);
    let first = app
        .visible_indices()
        .iter()
        .position(|&i| app.archive().tasks()[i].raw.ends_with("older0"))
        .unwrap();
    let text = walk_up_to(&mut app, first);
    assert!(text.contains("older0"), "{text}");
    assert!(text.contains("2026-05-01"), "{text}");
}

#[test]
fn selection_follows_tasks_after_delete_archive_and_recurrence() {
    // Delete an earlier task: later selections shift down with their task.
    let mut app = build_app("a\nb\nc\n");
    app.selection.toggle(2);
    app.delete(0);
    assert!(app.selection.is_selected(1));
    assert_eq!(app.tasks()[1].raw, "c");

    // Archive removes done lines before the selected one.
    let mut app = build_app("x 2026-05-01 done\nkeep\nselected\n");
    app.selection.toggle(2);
    app.archive_completed();
    assert_eq!(app.tasks()[1].raw, "selected");
    assert!(app.selection.is_selected(1));
    assert_eq!(app.selection.len(), 1);

    // A recurring task's successor is inserted after it.
    let mut app = build_app("water plants rec:1w\nselected\n");
    app.selection.toggle(1);
    app.toggle_complete(0);
    assert_eq!(app.tasks()[2].raw, "selected");
    assert!(app.selection.is_selected(2));
    assert_eq!(app.selection.len(), 1);
}
