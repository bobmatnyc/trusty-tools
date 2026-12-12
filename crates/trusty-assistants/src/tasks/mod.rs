//! Native task lists: lists and tasks an assistant keeps for itself and for
//! users, with no connector (#13437, first slice).
//!
//! Why: the owner wants internal lists for the assistant and for any user,
//! private by default, that survive a restart and refuse another user's
//! access. Google Tasks and Slack sync come in later slices.
//! What: [`principal`] names who acts (`user:<id>` or `assistant:<id>`);
//! [`record`] is the versioned line format; [`fold`] folds the lines and
//! holds the one access rule ([`TaskList::can_read`], [`TaskList::can_write`]);
//! [`store`] keeps `<home>/stores/tasks.jsonl`, append-only, locked per write
//! and read unlocked; [`cli`] is `ta tasks …`; [`ask_tool`] is the read-only
//! `task_lists` ask tool. An assignee is data only: it grants no access, and
//! this module calls no scheduler, handoff or connector.
//! Test: `tests` — the whole module; `tests/tasks_cli.rs` drives the binary;
//! `crate::ask::tests::task_lists_tests` covers the ask registry.

pub mod ask_tool;
pub mod cli;
pub mod fold;
pub mod principal;
pub mod record;
pub mod store;

#[cfg(test)]
mod tests;

use thiserror::Error;

pub use ask_tool::{TASK_LISTS_TOOL_NAME, TaskListsTool, viewer_for};
pub use fold::{Task, TaskFold, TaskList};
pub use principal::Principal;
pub use record::{ShareLevel, TaskRecord, TaskStatus};
pub use store::{NewList, NewTask, TaskEdit, TaskStore};

/// Exit status of a refused `ta tasks` request (bad flag or value, or a list
/// or task the caller cannot see or change).
/// Test: `another_users_list_exits_2_like_an_unknown_one` (`tests/tasks_cli.rs`).
pub const EXIT_REFUSED: u8 = 2;

/// Why a task operation failed.
///
/// Why: the CLI must tell a refused request (exit 2) from a store failure
/// (exit 1), and a list the caller may not see must read exactly like a list
/// that does not exist, so a refusal never reveals existence.
/// What: [`Self::NoSuchList`] and [`Self::NoSuchTask`] are the one answer for
/// both "missing" and "forbidden". [`Self::is_refusal`] is false only for
/// [`Self::Store`].
/// Test: `super::tests::access_tests::a_forbidden_list_reads_like_a_missing_one`.
#[derive(Debug, Error)]
pub enum TaskError {
    /// The command line was malformed.
    #[error("{0}\n\n{usage}", usage = cli::TASKS_USAGE_SHORT)]
    Usage(String),
    /// A value was refused (a principal, a title, a state, a date).
    #[error("{0}")]
    Invalid(String),
    /// No list the caller can see has this name or id.
    #[error("no list called `{0}` that you can see")]
    NoSuchList(String),
    /// No task the caller can see has this id.
    #[error("no task `{0}` that you can see")]
    NoSuchTask(String),
    /// The caller can read the list but holds no edit right on it.
    #[error("you can read list `{0}` but not change it")]
    ReadOnly(String),
    /// Only a list's owner shares, unshares or archives it.
    #[error("only the owner of list `{0}` can do that")]
    NotOwner(String),
    /// The caller used this idempotency key for a different task.
    #[error("idempotency key `{0}` was already used for a different task")]
    IdemConflict(String),
    /// The assistant id names no instance home; the text names the path.
    #[error("{0}")]
    UnknownAssistant(String),
    /// The store could not be opened, locked, read or written.
    #[error("task store: {0}")]
    Store(#[from] crate::handoff::HandoffError),
}

impl TaskError {
    /// Whether the request itself was refused (exit [`EXIT_REFUSED`]).
    /// Test: `another_users_list_exits_2_like_an_unknown_one` (`tests/tasks_cli.rs`).
    pub fn is_refusal(&self) -> bool {
        !matches!(self, Self::Store(_))
    }
}
