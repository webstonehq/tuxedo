//! Structured results returned by [`Store`](super::Store) operations.
//!
//! The core layer never produces user-facing strings (no flash, no stdout).
//! Each mutation returns an outcome enum carrying the data a caller needs to
//! render a message and, for the TUI, re-derive the cursor. The TUI maps these
//! to flash strings; the CLI maps them to stdout/exit codes.

use crate::todo::{ParseError, TagError};

/// An I/O or parse failure from a [`Store`](super::Store) operation.
#[derive(Debug)]
pub enum StoreError {
    /// Writing the todo file (`write_atomic`) failed.
    Write(std::io::Error),
    /// Reading or writing the sibling `done.txt` failed.
    ArchiveIo(std::io::Error),
    /// A constructed line failed to parse.
    Parse(ParseError),
    /// A `+project` / `@context` mutation was rejected.
    Tag(TagError),
    /// The `before_mutation` hook vetoed the change; carries its reason.
    Vetoed(String),
    /// todo.txt no longer held what the store last read when the write lock
    /// was taken (another process wrote in between). `Reloaded`: the disk
    /// content was adopted and history cleared; `ReadError`: it couldn't be
    /// read. Either way nothing was written; mutators report this as their
    /// `Aborted` outcome.
    Stale(Reconcile),
    /// done.txt no longer held what the mutation was computed from; the
    /// archive was reloaded from disk and nothing was written.
    DoneChanged,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Write(e) => write!(f, "write failed: {e}"),
            StoreError::ArchiveIo(e) => write!(f, "done.txt: {e}"),
            StoreError::Parse(e) => write!(f, "{e}"),
            StoreError::Tag(e) => write!(f, "{e}"),
            StoreError::Vetoed(reason) => write!(f, "blocked by hook: {reason}"),
            StoreError::Stale(Reconcile::ReadError) => {
                f.write_str("could not read the file to check it is unchanged")
            }
            StoreError::Stale(_) => f.write_str("file changed on disk; reloaded"),
            StoreError::DoneChanged => f.write_str("done.txt changed on disk; reloaded"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Result of reconciling in-memory state against the file on disk before a
/// mutation. `Reloaded`/`ReadError` mean the caller's mutation was aborted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconcile {
    /// Disk matches memory; safe to proceed.
    Unchanged,
    /// Disk differed; in-memory tasks were replaced and history cleared.
    Reloaded,
    /// A non-`NotFound` I/O error; tasks were preserved, mutation must abort.
    ReadError,
}

/// `parents` counts tasks completed by `complete_parent_with_subtasks`
/// because the completed task was their last open subtask.
#[derive(Debug)]
pub enum CompleteOutcome {
    Completed {
        abs: usize,
        parents: usize,
    },
    /// Completed a recurring task; the successor was inserted at `next`.
    CompletedSpawned {
        abs: usize,
        next: usize,
        parents: usize,
    },
    Uncompleted {
        abs: usize,
    },
    Aborted(Reconcile),
    OutOfRange,
    Error(StoreError),
}

#[derive(Debug)]
pub enum PriorityOutcome {
    Changed {
        abs: usize,
        priority: Option<char>,
    },
    Aborted(Reconcile),
    OutOfRange,
    /// The task is completed; its priority lives in a `pri:` tag until it is
    /// reactivated, so it can't be changed.
    TaskDone,
    Error(StoreError),
}

#[derive(Debug)]
pub enum MoveOutcome {
    Moved,
    Unchanged,
    Aborted(Reconcile),
    OutOfRange,
    Error(StoreError),
}

#[derive(Debug)]
pub enum DeleteOutcome {
    Deleted { abs: usize },
    Aborted(Reconcile),
    OutOfRange,
    Error(StoreError),
}

/// Core-level add result. Distinct from the App's `AddOutcome`
/// (`app::types::AddOutcome`), which additionally models the interactive
/// natural-language preview step — that lives only in the TUI.
#[derive(Debug)]
pub enum AddOutcome {
    Added { abs: usize },
    Empty,
    Aborted(Reconcile),
    Error(StoreError),
}

/// Result of [`Store::add_subtask`](super::Store::add_subtask).
#[derive(Debug)]
pub enum SubtaskOutcome {
    /// The child was appended at `abs` carrying `p:<id>`. `assigned` is true
    /// when this call also gave the parent its `id:`.
    Added {
        abs: usize,
        id: String,
        assigned: bool,
    },
    Empty,
    OutOfRange,
    Aborted(Reconcile),
    Error(StoreError),
}

/// Shared by `edit_line` (replace), `append_at`, `prepend_at`, and
/// `remove_term_at` — all "rewrite raw, re-parse, persist" operations.
#[derive(Debug)]
pub enum EditOutcome {
    Saved {
        abs: usize,
    },
    Empty,
    /// `remove_term_at`: the requested term wasn't present on the line.
    TermNotFound,
    OutOfRange,
    Aborted(Reconcile),
    Error(StoreError),
}

#[derive(Debug)]
pub enum TagOutcome {
    Added {
        abs: usize,
        name: String,
    },
    Removed {
        abs: usize,
        name: String,
    },
    /// Project already present (no-op).
    Unchanged,
    InvalidName,
    OutOfRange,
    Aborted(Reconcile),
    Error(StoreError),
}

#[derive(Debug)]
pub enum RenameOutcome {
    Done { renamed: usize },
    Unchanged,
    NothingToRename,
    InvalidName,
    Aborted(Reconcile),
    Error(StoreError),
}

#[derive(Debug)]
pub enum BulkCompleteOutcome {
    /// `parents`: tasks completed by `complete_parent_with_subtasks` because
    /// their last open subtask was among the completed ones.
    Done {
        completed: usize,
        spawned: usize,
        parents: usize,
    },
    NothingToComplete,
    Aborted(Reconcile),
    Error(StoreError),
}

#[derive(Debug)]
pub enum BulkDeleteOutcome {
    Done { deleted: usize },
    Nothing,
    Aborted(Reconcile),
    Error(StoreError),
}

/// Result of [`Store::update_many`](super::Store::update_many).
#[derive(Debug)]
pub enum BulkUpdateOutcome {
    /// `changed` tasks were rewritten, as one undo step.
    Done {
        changed: usize,
    },
    /// Every task already had the requested state; nothing was written.
    Unchanged,
    /// The edit was rejected (e.g. an invalid tag name); nothing was written.
    InvalidName,
    Aborted(Reconcile),
    Error(StoreError),
}

#[derive(Debug)]
pub enum ReplaceOutcome {
    Replaced,
    Aborted(Reconcile),
    Error(StoreError),
}

#[derive(Debug)]
pub enum ArchiveOutcome {
    Archived { count: usize },
    Nothing,
    Aborted(Reconcile),
    Error(StoreError),
}

#[derive(Debug)]
pub enum UnarchiveOutcome {
    Unarchived,
    OutOfRange,
    Aborted(Reconcile),
    /// `done.txt` changed under us; the mutation was refused and the archive
    /// reloaded from disk.
    DoneReloaded,
    Error(StoreError),
}

#[derive(Debug)]
pub enum ArchiveDeleteOutcome {
    Deleted,
    OutOfRange,
    DoneReloaded,
    Error(StoreError),
}

#[derive(Debug)]
pub enum UndoOutcome {
    Undone,
    Nothing,
    Aborted(Reconcile),
    /// The step being undone also rewrote `done.txt`, and `done.txt` has
    /// changed on disk since. Like an external `todo.txt` edit, this reloads
    /// the archive and clears undo history instead of clobbering the edit.
    DoneChanged,
    Error(StoreError),
}

/// Result of [`Store::run_pending_hook`](super::Store::run_pending_hook).
#[derive(Debug)]
pub struct HookRun {
    pub report: crate::hooks::HookReport,
    /// The hook rewrote `todo.txt` or `done.txt` and the store took the new
    /// content in; the caller should refresh any view of the tasks.
    pub adopted: bool,
}

/// Result of draining a sibling `inbox.txt`. Replaces the drain flash strings
/// the TUI used to emit inline; the caller renders this however it likes.
#[derive(Debug, Default)]
pub struct DrainReport {
    pub merged: usize,
    pub skipped: usize,
    /// A lock/read/write/cleanup failure message, if any.
    pub error: Option<String>,
    /// todo.txt changed on disk since the caller's last reconcile; the drain
    /// adopted it before merging.
    pub reloaded: bool,
}

impl DrainReport {
    /// True when nothing happened and there was no error — the common case.
    pub fn is_noop(&self) -> bool {
        self.merged == 0 && self.skipped == 0 && self.error.is_none() && !self.reloaded
    }
}
