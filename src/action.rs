//! Every discrete behavior the user can trigger, decoupled from the keystroke
//! that fires it. Lives at the crate root (not under `app`) so both the binary
//! (which dispatches actions in `apply_action`) and the command palette
//! (which lists them) can name them without a cyclic dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    CursorDown,
    CursorUp,
    CursorTop,
    CursorBottom,
    HalfPageDown,
    HalfPageUp,
    BeginAdd,
    /// `N` — open the add dialog for a subtask of the current task.
    AddSubtask,
    /// Edit the current task starting in Normal (vim) mode (`e`).
    BeginEdit,
    /// Edit the current task starting in Insert mode (`i`).
    BeginEditInsert,
    ToggleComplete,
    Delete,
    Reschedule,
    CyclePriority,
    MoveTaskDown,
    MoveTaskUp,
    BeginSearch,
    OpenHelp,
    OpenSettings,
    OpenCommandPalette,
    Undo,
    Redo,
    ToggleVisual,
    ToggleSelected,
    GoList,
    ToggleArchiveView,
    /// `C` — switch between the list and the month-grid calendar view.
    ToggleCalendarView,
    ArchiveCompleted,
    ArmF,
    PickProject,
    PickContext,
    /// `fd` — open the due-date picker.
    PickDueDate,
    /// `ff` — open the saved-search cycle picker.
    PickSavedFilter,
    /// `fs` — name the active `/`-search and persist it.
    SaveCurrentFilter,
    CycleSort,
    /// `fg` — open the grouping picker.
    PickGrouping,
    /// `za` — collapse or expand the group the cursor is in.
    ToggleGroup,
    BeginPromptProject,
    BeginPromptContext,
    /// `>` — move the current task to the next board column.
    StatusNext,
    /// `<` — move the current task to the previous board column.
    StatusPrev,
    /// `m` — prompt for the current task's `status:` value.
    BeginPromptStatus,
    /// `fm` — filter by status (j/k cycle).
    PickStatus,
    ToggleLeftPane,
    ToggleRightPane,
    CycleTheme,
    CycleDensity,
    ToggleLineNum,
    ToggleShowDone,
    ToggleShowFuture,
    ToggleShowBlocked,
    ToggleRelativeDates,
    CopyLine,
    CopyBody,
    OpenNote,
    EscapeStack,
    /// Open the phone-capture overlay (QR + URL). First invocation lazily
    /// binds the HTTP server; subsequent invocations just re-show the
    /// overlay.
    OpenShare,
    /// Open the theme picker dialog (j/k to preview, Enter to accept).
    OpenThemePicker,
    ChangeWeekStart,
    /// `Ctrl-O` — open the current task's link (URL, `link:`, or a
    /// `link.<key>` template) with the system opener.
    OpenLink,
    /// `#` — prompt for a GitHub issue number and append `github:<n>`.
    BeginPromptGithub,
    /// `E` — edit the current task's line in `$VISUAL` / `$EDITOR`.
    LaunchEditor,
    /// Open the whole todo.txt in `$VISUAL` / `$EDITOR`; the list reloads
    /// when the editor exits. No default key (command palette, or bind
    /// `edit_file` in keybinds.toml).
    EditFile,
    /// `.` — replay the last repeatable change (project, context, GitHub
    /// issue, priority, complete, delete) on the cursor task or the Visual
    /// selection.
    RepeatLast,
}

impl Action {
    pub fn from_keybind_name(s: &str) -> Option<Self> {
        let normalized = s.trim().replace('-', "_").to_ascii_lowercase();
        match normalized.as_str() {
            "quit" => Some(Self::Quit),
            "cursor_down" => Some(Self::CursorDown),
            "cursor_up" => Some(Self::CursorUp),
            "cursor_top" => Some(Self::CursorTop),
            "cursor_bottom" => Some(Self::CursorBottom),
            "half_page_down" => Some(Self::HalfPageDown),
            "half_page_up" => Some(Self::HalfPageUp),
            "begin_add" | "add" => Some(Self::BeginAdd),
            "add_subtask" | "subtask" => Some(Self::AddSubtask),
            "begin_edit" | "edit" => Some(Self::BeginEdit),
            "begin_edit_insert" | "edit_insert" => Some(Self::BeginEditInsert),
            "toggle_complete" => Some(Self::ToggleComplete),
            "delete" => Some(Self::Delete),
            "reschedule" => Some(Self::Reschedule),
            "cycle_priority" => Some(Self::CyclePriority),
            "move_task_down" => Some(Self::MoveTaskDown),
            "move_task_up" => Some(Self::MoveTaskUp),
            "begin_search" | "search" => Some(Self::BeginSearch),
            "open_help" | "help" => Some(Self::OpenHelp),
            "open_settings" | "settings" => Some(Self::OpenSettings),
            "open_command_palette" | "command_palette" => Some(Self::OpenCommandPalette),
            "undo" => Some(Self::Undo),
            "redo" => Some(Self::Redo),
            "toggle_visual" => Some(Self::ToggleVisual),
            "toggle_selected" => Some(Self::ToggleSelected),
            "go_list" | "list" => Some(Self::GoList),
            "toggle_archive_view" | "archive_view" => Some(Self::ToggleArchiveView),
            "toggle_calendar_view" | "calendar_view" | "calendar" => Some(Self::ToggleCalendarView),
            "archive_completed" => Some(Self::ArchiveCompleted),
            "arm_f" => Some(Self::ArmF),
            "pick_project" => Some(Self::PickProject),
            "pick_context" => Some(Self::PickContext),
            "pick_status" => Some(Self::PickStatus),
            "status_next" => Some(Self::StatusNext),
            "status_prev" => Some(Self::StatusPrev),
            "begin_prompt_status" | "prompt_status" => Some(Self::BeginPromptStatus),
            "pick_due_date" => Some(Self::PickDueDate),
            "pick_saved_filter" => Some(Self::PickSavedFilter),
            "save_current_filter" => Some(Self::SaveCurrentFilter),
            "cycle_sort" => Some(Self::CycleSort),
            "pick_grouping" => Some(Self::PickGrouping),
            "toggle_group" => Some(Self::ToggleGroup),
            "begin_prompt_project" | "prompt_project" => Some(Self::BeginPromptProject),
            "begin_prompt_context" | "prompt_context" => Some(Self::BeginPromptContext),
            "toggle_left_pane" => Some(Self::ToggleLeftPane),
            "toggle_right_pane" => Some(Self::ToggleRightPane),
            "cycle_theme" => Some(Self::CycleTheme),
            "cycle_density" => Some(Self::CycleDensity),
            "toggle_line_num" | "toggle_line_numbers" => Some(Self::ToggleLineNum),
            "toggle_show_done" => Some(Self::ToggleShowDone),
            "toggle_show_future" => Some(Self::ToggleShowFuture),
            "toggle_show_blocked" => Some(Self::ToggleShowBlocked),
            "toggle_relative_dates" => Some(Self::ToggleRelativeDates),
            "copy_line" => Some(Self::CopyLine),
            "copy_body" => Some(Self::CopyBody),
            // `create_or_open_note` / `create_note` named the old `O` action,
            // now folded into `o`; keep accepting them in keybinds.toml.
            "open_note" | "note" | "create_or_open_note" | "create_note" => Some(Self::OpenNote),
            "escape_stack" | "escape" => Some(Self::EscapeStack),
            "open_share" | "share" => Some(Self::OpenShare),
            "open_theme_picker" | "theme_picker" => Some(Self::OpenThemePicker),
            "change_week_start" => Some(Self::ChangeWeekStart),
            "open_link" => Some(Self::OpenLink),
            "begin_prompt_github" | "prompt_github" => Some(Self::BeginPromptGithub),
            "launch_editor" => Some(Self::LaunchEditor),
            "edit_file" => Some(Self::EditFile),
            "repeat_last" | "repeat" => Some(Self::RepeatLast),
            _ => None,
        }
    }
}

/// Motions inside the `↻ REPEAT` recurrence-builder overlay. Separate from
/// [`Action`] because the overlay owns the keyboard while it is open, so its
/// keys occupy their own namespace and can safely reuse letters (`h`, `l`)
/// that mean something else in normal mode. Bound under `[recurrence]` in
/// `keybinds.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecAction {
    /// Move focus to the next field (interval → unit → mode, wrapping).
    FocusNext,
    /// Move focus to the previous field.
    FocusPrev,
    /// Increment the focused field: bump the interval, or cycle the unit /
    /// mode forward.
    ValueNext,
    /// Decrement the focused field.
    ValuePrev,
    /// Write the `rec:` token and close.
    Accept,
    /// Close without writing.
    Cancel,
}

impl RecAction {
    /// Map a `keybinds.toml` key name to an action. Aliases mirror the
    /// vocabulary used by `[normal]`: both a descriptive name and a shorter
    /// one where an obvious short form exists.
    pub fn from_keybind_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "focus_next" | "next_field" => Some(Self::FocusNext),
            "focus_prev" | "prev_field" => Some(Self::FocusPrev),
            "value_next" | "increase" => Some(Self::ValueNext),
            "value_prev" | "decrease" => Some(Self::ValuePrev),
            "accept" | "save" => Some(Self::Accept),
            "cancel" => Some(Self::Cancel),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rec_actions_are_rebindable() {
        assert_eq!(
            RecAction::from_keybind_name("focus_next"),
            Some(RecAction::FocusNext)
        );
        assert_eq!(
            RecAction::from_keybind_name("next_field"),
            Some(RecAction::FocusNext)
        );
        assert_eq!(
            RecAction::from_keybind_name("increase"),
            Some(RecAction::ValueNext)
        );
        assert_eq!(
            RecAction::from_keybind_name("decrease"),
            Some(RecAction::ValuePrev)
        );
        assert_eq!(
            RecAction::from_keybind_name("cancel"),
            Some(RecAction::Cancel)
        );
        assert_eq!(RecAction::from_keybind_name("nope"), None);
    }

    #[test]
    fn reschedule_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("reschedule"),
            Some(Action::Reschedule)
        );
    }

    #[test]
    fn repeat_last_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("repeat_last"),
            Some(Action::RepeatLast)
        );
    }

    #[test]
    fn open_theme_picker_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("open_theme_picker"),
            Some(Action::OpenThemePicker)
        );
        assert_eq!(
            Action::from_keybind_name("theme_picker"),
            Some(Action::OpenThemePicker)
        );
    }

    #[test]
    fn open_note_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("open_note"),
            Some(Action::OpenNote)
        );
        assert_eq!(Action::from_keybind_name("note"), Some(Action::OpenNote));
        assert_eq!(
            Action::from_keybind_name("create_or_open_note"),
            Some(Action::OpenNote)
        );
        assert_eq!(
            Action::from_keybind_name("create_note"),
            Some(Action::OpenNote)
        );
    }

    #[test]
    fn task_movement_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("move_task_down"),
            Some(Action::MoveTaskDown)
        );
        assert_eq!(
            Action::from_keybind_name("move_task_up"),
            Some(Action::MoveTaskUp)
        );
    }

    #[test]
    fn add_subtask_is_rebindable() {
        assert_eq!(
            Action::from_keybind_name("add_subtask"),
            Some(Action::AddSubtask)
        );
    }
}
