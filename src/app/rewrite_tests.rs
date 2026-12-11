//! Index-holding UI state across a store rewrite (disk reload or adopted
//! hook rewrite), and the share overlay's server lookup.
#![allow(clippy::unwrap_used)]

use super::test_support::build_app;
use super::*;
#[cfg(unix)]
use crate::core::AddOutcome as CoreAdd;
#[cfg(unix)]
use crate::hooks::HookConfig;

#[cfg(unix)]
fn raws(app: &App) -> Vec<&str> {
    app.tasks().iter().map(|t| t.raw.as_str()).collect()
}

/// App over `body` whose `after_mutation` hook reverses the line order of
/// todo.txt, so every adopted rewrite moves tasks to other indices.
#[cfg(unix)]
fn app_with_reversing_hook(body: &str) -> (App, PathBuf) {
    let dir = crate::hooks::test_dir("app-rewrite");
    let script = crate::hooks::write_test_script(
        &dir,
        r#"f="$TUXEDO_TODO_FILE"; awk '{ l[NR] = $0 } END { for (i = NR; i > 0; i--) print l[i] }' "$f" > "$f.tmp" && mv "$f.tmp" "$f""#,
    );
    let mut app = build_app(body);
    app.store.set_hooks(HookConfig {
        after_mutation: Some(script),
        ..Default::default()
    });
    (app, dir)
}

#[cfg(unix)]
#[test]
fn hook_rewrite_retargets_open_edit_dialog() {
    let (mut app, dir) = app_with_reversing_hook("a\nb\n");
    app.selection.enter_edit(0, "a".into());
    app.draft_set("a edited".into());
    app.mode = Mode::Insert;
    // A commit made while the dialog is open (e.g. an inbox drain on an
    // idle tick) runs the hook, which reorders the file.
    assert!(matches!(
        app.store.add_finalized("c"),
        CoreAdd::Added { .. }
    ));
    app.run_pending_hook();
    assert_eq!(raws(&app), ["2026-05-06 c", "b", "a"]);
    assert_eq!(app.selection.editing(), Some(2));
    assert_eq!(app.save_edit(), AddOutcome::Saved);
    let mut saved = raws(&app);
    saved.sort_unstable();
    assert_eq!(saved, ["2026-05-06 c", "a edited", "b"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn hook_rewrite_of_edited_line_marks_draft_stale() {
    let dir = crate::hooks::test_dir("app-rewrite-stale");
    let script = crate::hooks::write_test_script(
        &dir,
        r#"f="$TUXEDO_TODO_FILE"; sed 's/^a$/a +linted/' "$f" > "$f.tmp" && mv "$f.tmp" "$f""#,
    );
    let mut app = build_app("a\nb\n");
    app.store.set_hooks(HookConfig {
        after_mutation: Some(script),
        ..Default::default()
    });
    app.selection.enter_edit(0, "a".into());
    app.draft_set("a edited".into());
    app.mode = Mode::Insert;
    assert!(matches!(
        app.store.add_finalized("c"),
        CoreAdd::Added { .. }
    ));
    app.run_pending_hook();
    assert!(app.selection.edit_stale());
    assert_eq!(app.save_edit(), AddOutcome::Invalid);
    assert_eq!(raws(&app), ["a +linted", "b", "2026-05-06 c"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn hook_rewrite_closes_prompt_opened_from_visual() {
    let (mut app, dir) = app_with_reversing_hook("a\nb\n");
    app.mode = Mode::Visual;
    app.selection.toggle(1);
    app.open_prompt(Mode::PromptProject);
    assert!(matches!(
        app.store.add_finalized("c"),
        CoreAdd::Added { .. }
    ));
    app.run_pending_hook();
    assert_eq!(app.mode, Mode::Visual);
    assert!(!app.bulk_active());
    assert_eq!(
        app.flash_active(),
        Some("hook rewrote tasks; selection cleared, prompt closed")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reload_closes_prompt_opened_from_visual() {
    let mut app = build_app("a\nb\n");
    app.mode = Mode::Visual;
    app.selection.toggle(1);
    app.open_prompt(Mode::PromptContext);
    std::fs::write(&app.file_path, "b\na\nc\n").unwrap();
    assert!(!app.check_external_changes());
    assert_eq!(app.mode, Mode::Visual);
    assert!(app.selection.is_empty());
    assert_eq!(
        app.flash_active(),
        Some("file changed on disk — reloaded; selection cleared, prompt closed")
    );
}

#[test]
fn reload_keeps_prompt_opened_from_normal() {
    let mut app = build_app("a\nb\n");
    app.open_prompt(Mode::PromptContext);
    std::fs::write(&app.file_path, "b\na\nc\n").unwrap();
    assert!(!app.check_external_changes());
    assert_eq!(app.mode, Mode::PromptContext);
    assert_eq!(app.flash_active(), Some("file changed on disk — reloaded"));
}

fn share(url: &str) -> ShareInfo {
    ShareInfo {
        url: url.into(),
        qr: String::new(),
        token: "t".into(),
        port: 1,
    }
}

#[test]
fn share_rechecks_background_server_and_falls_back_to_own() {
    let mut app = build_app("a\n");
    let start = |_: &mut App| -> Result<ShareInfo, String> { panic!("must not bind") };
    let info = app
        .ensure_share_with(|_| Some(share("http://bg")), start)
        .unwrap();
    assert_eq!(info.url, "http://bg");
    // The background server stopped: bind our own instead of showing a
    // dead URL.
    let info = app
        .ensure_share_with(|_| None, |_| Ok(share("http://own")))
        .unwrap();
    assert_eq!(info.url, "http://own");
    // Our own server lives as long as the TUI: no further lookups or binds.
    let info = app
        .ensure_share_with(|_| panic!("must not look up"), start)
        .unwrap();
    assert_eq!(info.url, "http://own");
}

#[test]
fn failed_share_bind_drops_dead_background_info() {
    let mut app = build_app("a\n");
    app.ensure_share_with(|_| Some(share("http://bg")), |_| unreachable!())
        .unwrap();
    let err = app
        .ensure_share_with(|_| None, |_| Err("bind failed".into()))
        .unwrap_err();
    assert_eq!(err, "bind failed");
    assert!(app.share_info().is_none());
}

#[test]
fn drain_that_adopted_a_disk_change_reloads_the_view() {
    let mut app = build_app("a\nb\n");
    app.mode = Mode::Visual;
    app.selection.toggle(1);
    app.apply_drain(DrainReport {
        reloaded: true,
        ..DrainReport::default()
    });
    assert!(app.selection.is_empty());
    assert_eq!(app.flash_active(), Some("file changed on disk — reloaded"));
}

#[test]
fn reload_cancels_bulk_reschedule_calendar() {
    let mut app = build_app("a\nb\n");
    app.mode = Mode::Visual;
    app.selection.toggle(0);
    app.selection.toggle(1);
    app.begin_reschedule_selected();
    assert!(app.calendar_state().is_some_and(|s| s.bulk));
    std::fs::write(&app.file_path, "b\na\nc\n").unwrap();
    assert!(!app.check_external_changes());
    assert_eq!(app.mode, Mode::Visual);
    assert!(app.calendar_state().is_none());
    assert_eq!(
        app.flash_active(),
        Some("file changed on disk — reloaded; selection cleared, reschedule cancelled")
    );
    // Nothing was recorded for `.`: repeating leaves the cursor task alone.
    app.mode = Mode::Normal;
    app.repeat_last();
    assert!(app.store.tasks().iter().all(|t| t.due.is_none()));
}

#[test]
fn welcome_screen_leaves_inbox_alone() {
    let dir = super::test_support::test_path().with_extension("welcome");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("inbox.txt"), "# note\nbuy milk\n").unwrap();
    let todo = dir.join("todo.txt");
    let mut app = App::new(
        todo.clone(),
        String::new(),
        "2026-05-06".into(),
        Config::default(),
    );
    app.mode = Mode::Welcome;
    assert!(app.check_external_changes());
    assert_eq!(app.poll_external_changes(), Reconcile::Unchanged);
    assert!(!todo.exists());
    assert_eq!(
        std::fs::read_to_string(dir.join("inbox.txt")).unwrap(),
        "# note\nbuy milk\n"
    );
    assert!(app.tasks().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn editor_edit_after_disk_change_reopens_dialog_on_the_moved_task() {
    let mut app = build_app("a\nb\n");
    std::fs::write(&app.file_path, "c\nb\na\n").unwrap();
    app.finish_editor_edit(0, "a".into(), Ok(Some("a edited".into())));
    assert_eq!(app.mode, Mode::Insert);
    assert_eq!(app.selection.editing(), Some(2));
    assert_eq!(app.draft.text(), "a edited");
    assert_eq!(
        app.flash_active(),
        Some("file changed on disk — reloaded; edit kept, Enter saves it")
    );
    assert_eq!(app.save_edit(), AddOutcome::Saved);
    assert_eq!(
        std::fs::read_to_string(&app.file_path).unwrap(),
        "c\nb\na edited\n"
    );
}

#[test]
fn editor_edit_of_vanished_task_is_kept_as_new_task_draft() {
    let mut app = build_app("a\n");
    app.finish_editor_edit(5, "z".into(), Ok(Some("z edited".into())));
    assert_eq!(app.mode, Mode::Insert);
    assert_eq!(app.selection.editing(), None);
    assert_eq!(app.draft.text(), "z edited");
}

#[cfg(unix)]
#[test]
fn editor_edit_vetoed_by_hook_reopens_dialog_with_text() {
    let dir = crate::hooks::test_dir("app-editor-veto");
    let script = crate::hooks::write_test_script(&dir, "echo nope >&2; exit 1");
    let mut app = build_app("a\nb\n");
    app.store.set_hooks(HookConfig {
        before_mutation: Some(script),
        ..Default::default()
    });
    app.finish_editor_edit(1, "b".into(), Ok(Some("b edited".into())));
    assert_eq!(raws(&app), ["a", "b"]);
    assert_eq!(app.mode, Mode::Insert);
    assert_eq!(app.selection.editing(), Some(1));
    assert!(!app.selection.edit_stale());
    assert_eq!(app.draft.text(), "b edited");
    let flash = app.flash_active().unwrap();
    assert!(flash.starts_with("blocked by hook"), "{flash}");
    assert!(flash.ends_with("; edit kept"), "{flash}");
    let _ = std::fs::remove_dir_all(&dir);
}
