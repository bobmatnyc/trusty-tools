//! The task store's line format (#13437).
//!
//! Why: one append-only file holds every list and task change, so a restart
//! reads the same state and no change is ever rewritten in place.
//! What: [`TaskRecord`] is one versioned line (`v: 1`), tagged by `kind`.
//! Tasks are never deleted; `cancelled` is a state. [`TaskStatus`] and
//! [`ShareLevel`] are the enumerations the records carry.
//! Test: `super::tests::store_tests::a_new_store_instance_reads_the_same_fold`,
//! `super::tests::store_tests::an_unknown_version_is_an_error`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::TaskError;
use super::principal::Principal;
use crate::handoff::ledger::JsonlRecord;

/// Record format version written by this build.
pub const TASK_RECORD_VERSION: u32 = 1;

/// A task's state. Tasks are never deleted.
/// Test: `super::tests::store_tests::done_reopen_and_cancel_change_the_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Open,
    InProgress,
    Blocked,
    Done,
    Cancelled,
}

impl TaskStatus {
    /// Parse the wire spelling (`open`, `in_progress`, `blocked`, `done`,
    /// `cancelled`).
    pub fn parse(raw: &str) -> Result<Self, TaskError> {
        Ok(match raw {
            "open" => Self::Open,
            "in_progress" => Self::InProgress,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "cancelled" => Self::Cancelled,
            other => {
                return Err(TaskError::Invalid(format!(
                    "unknown state `{other}`; give open, in_progress, blocked, done or cancelled"
                )));
            }
        })
    }

    /// The wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether the task still needs doing (open, in progress or blocked).
    pub fn is_live(self) -> bool {
        matches!(self, Self::Open | Self::InProgress | Self::Blocked)
    }
}

/// What a share grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareLevel {
    /// Read the list and its tasks.
    Read,
    /// Read, and add or change tasks.
    Edit,
}

/// One task store line.
/// Test: `super::tests::store_tests::a_new_store_instance_reads_the_same_fold`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskRecord {
    /// A new list. `acting_assistant` is the store's own instance.
    ListCreated {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        name: String,
        owner: Principal,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<Principal>,
        creator: Principal,
        acting_assistant: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// `with` may now read (or edit) the list.
    ListShared {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        by: Principal,
        with: Principal,
        level: ShareLevel,
    },
    /// `with`'s share is gone.
    ListUnshared {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        by: Principal,
        with: Principal,
    },
    /// The list is hidden from every view; its lines stay.
    ListArchived {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        by: Principal,
    },
    /// A new task in `list`. `idem` makes a retried add a no-op.
    TaskCreated {
        v: u32,
        id: String,
        list: String,
        at: DateTime<Utc>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due: Option<String>,
        creator: Principal,
        acting_assistant: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignee: Option<Principal>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idem: Option<String>,
    },
    /// Changed text fields; `rev` is the task's revision after this edit. An
    /// empty description or due clears it.
    TaskEdited {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        by: Principal,
        rev: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due: Option<String>,
    },
    /// The task's state changed.
    TaskState {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        by: Principal,
        state: TaskStatus,
    },
    /// The task's assignee changed; `None` clears it. Data only: it grants
    /// no access and starts nothing.
    TaskAssigned {
        v: u32,
        id: String,
        at: DateTime<Utc>,
        by: Principal,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assignee: Option<Principal>,
    },
}

impl TaskRecord {
    /// The list or task id the record is about.
    pub fn id(&self) -> &str {
        match self {
            Self::ListCreated { id, .. }
            | Self::ListShared { id, .. }
            | Self::ListUnshared { id, .. }
            | Self::ListArchived { id, .. }
            | Self::TaskCreated { id, .. }
            | Self::TaskEdited { id, .. }
            | Self::TaskState { id, .. }
            | Self::TaskAssigned { id, .. } => id,
        }
    }
}

impl JsonlRecord for TaskRecord {
    const VERSION: u32 = TASK_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::ListCreated { v, .. }
            | Self::ListShared { v, .. }
            | Self::ListUnshared { v, .. }
            | Self::ListArchived { v, .. }
            | Self::TaskCreated { v, .. }
            | Self::TaskEdited { v, .. }
            | Self::TaskState { v, .. }
            | Self::TaskAssigned { v, .. } => *v,
        }
    }
}
