//! The task store: `<home>/stores/tasks.jsonl`, one per assistant (#13437).
//!
//! Why: lists must survive a restart, and the CLI and later the ask path all
//! write one file; an append-only log under an exclusive lock loses no record
//! to a concurrent writer, and folding it gives every reader the same view.
//! What: [`TaskRecord`] lines through [`LockedJsonl`] (the plan store's and
//! handoff ledger's format). A write opens and locks the file, folds it,
//! checks access, mints any id, appends at most one record and drops the
//! lock. [`TaskStore::fold`] reads without the lock, so a reader never waits
//! on a writer. `acting_assistant` on every new list and task is the store's
//! own instance, never an argument.
//! Test: `super::tests::store_tests` — the whole module.

use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};

use super::TaskError;
use super::fold::{Task, TaskFold, TaskList};
use super::principal::Principal;
use super::record::{ShareLevel, TASK_RECORD_VERSION, TaskRecord, TaskStatus};
use crate::assistants::AssistantHome;
use crate::handoff::ledger::{LockedJsonl, read_unlocked};

/// File name of the task store inside the home's `stores/` directory.
pub const TASKS_FILE: &str = "tasks.jsonl";

/// Hex characters in a minted list or task id.
const ID_LEN: usize = 12;

/// Longest list name, task title, source and idempotency key.
const MAX_NAME: usize = 80;
const MAX_TITLE: usize = 200;
const MAX_DESCRIPTION: usize = 2_000;
const MAX_SOURCE: usize = 200;
const MAX_IDEM: usize = 64;

/// A new list, as the caller asks for it.
#[derive(Debug, Clone)]
pub struct NewList {
    pub name: String,
    pub owner: Principal,
    pub target: Option<Principal>,
    pub source: Option<String>,
}

/// A new task, as the caller asks for it. `list` is a name or an id.
#[derive(Debug, Clone, Default)]
pub struct NewTask {
    pub list: String,
    pub title: String,
    pub description: Option<String>,
    pub due: Option<String>,
    pub assignee: Option<Principal>,
    pub source: Option<String>,
    pub idem: Option<String>,
}

/// The text fields an edit changes; `None` leaves a field as it is, and an
/// empty description or due clears it.
#[derive(Debug, Clone, Default)]
pub struct TaskEdit {
    pub title: Option<String>,
    pub description: Option<String>,
    pub due: Option<String>,
}

/// One assistant's task store. Holds no lock and no open file.
/// Test: `super::tests::store_tests` — the whole module.
#[derive(Debug, Clone)]
pub struct TaskStore {
    path: PathBuf,
    assistant: String,
}

impl TaskStore {
    /// The store of an assistant instance home. Touches no filesystem.
    pub fn for_home(home: &AssistantHome) -> Self {
        Self::at(
            home.stores_dir().join(TASKS_FILE),
            home.id().as_str().to_string(),
        )
    }

    /// The store at `path`, acting as assistant instance `assistant`.
    /// Touches no filesystem.
    pub fn at(path: impl Into<PathBuf>, assistant: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            assistant: assistant.into(),
        }
    }

    /// The store file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The instance this store acts as.
    pub fn assistant(&self) -> Principal {
        Principal::Assistant(self.assistant.clone())
    }

    /// Read and fold the store without its lock; a missing file is empty and
    /// is not created, and a torn last line is ignored.
    /// Test: `super::tests::store_tests::a_torn_last_line_keeps_earlier_tasks`.
    pub fn fold(&self) -> Result<TaskFold, TaskError> {
        Ok(TaskFold::from_records(&read_unlocked::<TaskRecord>(
            &self.path,
        )?))
    }

    /// Create a list for `new.owner`, made by `by`.
    ///
    /// What: refuses an empty or over-long name and a second live list of
    /// the same owner with the same name (any case); mints a 12-hex id.
    /// Test: `super::tests::access_tests::lists_for_two_users_and_an_assistant_survive_reopen`.
    pub async fn create_list(
        &self,
        by: &Principal,
        new: NewList,
        now: DateTime<Utc>,
    ) -> Result<TaskList, TaskError> {
        let name = checked("list name", &new.name, MAX_NAME)?;
        let source = optional("source", new.source, MAX_SOURCE)?;
        let mut minted = String::new();
        let fold = self
            .apply(|fold| {
                let clash = fold
                    .visible_lists(&new.owner)
                    .into_iter()
                    .any(|l| l.owner == new.owner && l.name.to_lowercase() == name.to_lowercase());
                if clash {
                    return Err(TaskError::Invalid(format!(
                        "{} already has a list called `{name}`",
                        new.owner
                    )));
                }
                minted = mint(fold);
                Ok(Some(TaskRecord::ListCreated {
                    v: TASK_RECORD_VERSION,
                    id: minted.clone(),
                    at: now,
                    name: name.clone(),
                    owner: new.owner,
                    target: new.target,
                    creator: by.clone(),
                    acting_assistant: self.assistant.clone(),
                    source,
                }))
            })
            .await?;
        list_of(&fold, &minted)
    }

    /// Share list `list` with `with` at `level`; owner only.
    /// Test: `super::tests::access_tests::a_share_grants_exactly_that_principal`.
    pub async fn share(
        &self,
        by: &Principal,
        list: &str,
        with: Principal,
        level: ShareLevel,
        now: DateTime<Utc>,
    ) -> Result<TaskList, TaskError> {
        let mut id = String::new();
        let fold = self
            .apply(|fold| {
                let found = owned(fold, by, list)?;
                id = found.id.clone();
                if found.owner == with {
                    return Err(TaskError::Invalid("the owner needs no share".to_string()));
                }
                if found.shares.get(&with) == Some(&level) {
                    return Ok(None);
                }
                Ok(Some(TaskRecord::ListShared {
                    v: TASK_RECORD_VERSION,
                    id: id.clone(),
                    at: now,
                    by: by.clone(),
                    with,
                    level,
                }))
            })
            .await?;
        list_of(&fold, &id)
    }

    /// Remove `with`'s share of list `list`; owner only.
    /// Test: `super::tests::access_tests::unshare_removes_access`.
    pub async fn unshare(
        &self,
        by: &Principal,
        list: &str,
        with: Principal,
        now: DateTime<Utc>,
    ) -> Result<TaskList, TaskError> {
        let mut id = String::new();
        let fold = self
            .apply(|fold| {
                let found = owned(fold, by, list)?;
                id = found.id.clone();
                if !found.shares.contains_key(&with) {
                    return Ok(None);
                }
                Ok(Some(TaskRecord::ListUnshared {
                    v: TASK_RECORD_VERSION,
                    id: id.clone(),
                    at: now,
                    by: by.clone(),
                    with,
                }))
            })
            .await?;
        list_of(&fold, &id)
    }

    /// Archive list `list`, hiding it from every view; owner only.
    /// Test: `super::tests::access_tests::an_archived_list_is_hidden`.
    pub async fn archive_list(
        &self,
        by: &Principal,
        list: &str,
        now: DateTime<Utc>,
    ) -> Result<TaskList, TaskError> {
        let mut id = String::new();
        let fold = self
            .apply(|fold| {
                id = owned(fold, by, list)?.id.clone();
                Ok(Some(TaskRecord::ListArchived {
                    v: TASK_RECORD_VERSION,
                    id: id.clone(),
                    at: now,
                    by: by.clone(),
                }))
            })
            .await?;
        list_of(&fold, &id)
    }

    /// Add a task to a list `by` can write.
    ///
    /// Why: a retried add (a double click, a re-sent turn) must not make a
    /// second task.
    /// What: with `idem`, an earlier task `by` added with the same key is
    /// returned and nothing is written when its list and title match, and is
    /// [`TaskError::IdemConflict`] otherwise. The check and the append run
    /// under one lock.
    /// Test: `super::tests::store_tests::an_idem_retry_adds_no_duplicate`,
    /// `super::tests::store_tests::concurrent_adds_keep_lines_whole`.
    pub async fn add_task(
        &self,
        by: &Principal,
        new: NewTask,
        now: DateTime<Utc>,
    ) -> Result<Task, TaskError> {
        let title = checked("title", &new.title, MAX_TITLE)?;
        let description = optional("description", new.description, MAX_DESCRIPTION)?;
        let due = new.due.as_deref().map(checked_due).transpose()?;
        let source = optional("source", new.source, MAX_SOURCE)?;
        let idem = optional("idempotency key", new.idem, MAX_IDEM)?;
        let mut minted = String::new();
        let fold = self
            .apply(|fold| {
                let list = writable(fold, by, &new.list)?;
                if let Some(key) = idem.as_deref()
                    && let Some(earlier) = fold.by_idem(by, key)
                {
                    if earlier.list != list.id || earlier.title != title {
                        return Err(TaskError::IdemConflict(key.to_string()));
                    }
                    minted = earlier.id.clone();
                    return Ok(None);
                }
                minted = mint(fold);
                Ok(Some(TaskRecord::TaskCreated {
                    v: TASK_RECORD_VERSION,
                    id: minted.clone(),
                    list: list.id.clone(),
                    at: now,
                    title: title.clone(),
                    description,
                    due,
                    creator: by.clone(),
                    acting_assistant: self.assistant.clone(),
                    assignee: new.assignee,
                    source,
                    idem,
                }))
            })
            .await?;
        task_of(&fold, &minted)
    }

    /// Change a task's title, description or due date.
    /// Test: `super::tests::store_tests::an_edit_bumps_the_revision`,
    /// `super::tests::access_tests::a_target_reads_but_cannot_edit_without_a_share`.
    pub async fn edit_task(
        &self,
        by: &Principal,
        id: &str,
        edit: TaskEdit,
        now: DateTime<Utc>,
    ) -> Result<Task, TaskError> {
        let title = edit
            .title
            .as_deref()
            .map(|t| checked("title", t, MAX_TITLE))
            .transpose()?;
        let description = match edit.description {
            Some(d) if d.trim().is_empty() => Some(String::new()),
            other => optional("description", other, MAX_DESCRIPTION)?,
        };
        let due = match edit.due.as_deref() {
            Some(d) if d.trim().is_empty() => Some(String::new()),
            Some(d) => Some(checked_due(d)?),
            None => None,
        };
        if title.is_none() && description.is_none() && due.is_none() {
            return Err(TaskError::Invalid(
                "nothing to change: give a title, description or due date".to_string(),
            ));
        }
        self.change(by, id, |task| {
            Some(TaskRecord::TaskEdited {
                v: TASK_RECORD_VERSION,
                id: id.to_string(),
                at: now,
                by: by.clone(),
                rev: task.rev.saturating_add(1),
                title,
                description,
                due,
            })
        })
        .await
    }

    /// Set a task's state; the same state writes nothing.
    /// Test: `super::tests::store_tests::done_reopen_and_cancel_change_the_state`.
    pub async fn set_state(
        &self,
        by: &Principal,
        id: &str,
        state: TaskStatus,
        now: DateTime<Utc>,
    ) -> Result<Task, TaskError> {
        self.change(by, id, |task| {
            (task.state != state).then(|| TaskRecord::TaskState {
                v: TASK_RECORD_VERSION,
                id: id.to_string(),
                at: now,
                by: by.clone(),
                state,
            })
        })
        .await
    }

    /// Set or clear a task's assignee; the same assignee writes nothing.
    ///
    /// What: one `task_assigned` record and nothing else: no share, no
    /// schedule, no handoff, no connector call.
    /// Test: `super::tests::access_tests::assignment_appends_one_record_and_calls_nothing`.
    pub async fn assign(
        &self,
        by: &Principal,
        id: &str,
        assignee: Option<Principal>,
        now: DateTime<Utc>,
    ) -> Result<Task, TaskError> {
        self.change(by, id, |task| {
            (task.assignee != assignee).then(|| TaskRecord::TaskAssigned {
                v: TASK_RECORD_VERSION,
                id: id.to_string(),
                at: now,
                by: by.clone(),
                assignee: assignee.clone(),
            })
        })
        .await
    }

    /// One locked change to task `id`, which `by` must be able to write.
    async fn change<F>(&self, by: &Principal, id: &str, record: F) -> Result<Task, TaskError>
    where
        F: FnOnce(&Task) -> Option<TaskRecord>,
    {
        let fold = self
            .apply(|fold| {
                let (task, list) = fold.readable_task(by, id)?;
                if !list.can_write(by) {
                    return Err(TaskError::ReadOnly(list.name.clone()));
                }
                Ok(record(task))
            })
            .await?;
        task_of(&fold, id)
    }

    /// One locked operation: open, fold, decide, append at most one record,
    /// fold again, drop the lock.
    /// Test: `super::tests::store_tests::concurrent_adds_keep_lines_whole`.
    async fn apply<F>(&self, decide: F) -> Result<TaskFold, TaskError>
    where
        F: FnOnce(&TaskFold) -> Result<Option<TaskRecord>, TaskError>,
    {
        let mut log = LockedJsonl::<TaskRecord>::open(&self.path).await?;
        let fold = TaskFold::from_records(log.records());
        let Some(record) = decide(&fold)? else {
            return Ok(fold);
        };
        log.append(record)?;
        Ok(TaskFold::from_records(log.records()))
    }
}

/// The list `by` names, which `by` must own; a list `by` cannot read is
/// [`TaskError::NoSuchList`].
fn owned<'a>(fold: &'a TaskFold, by: &Principal, list: &str) -> Result<&'a TaskList, TaskError> {
    let found = fold.resolve_list(by, list)?;
    if &found.owner != by {
        return Err(TaskError::NotOwner(found.name.clone()));
    }
    Ok(found)
}

/// The list `by` names, which `by` must be able to write.
fn writable<'a>(fold: &'a TaskFold, by: &Principal, list: &str) -> Result<&'a TaskList, TaskError> {
    let found = fold.resolve_list(by, list)?;
    if !found.can_write(by) {
        return Err(TaskError::ReadOnly(found.name.clone()));
    }
    Ok(found)
}

/// A 12-hex id no list or task in `fold` uses.
fn mint(fold: &TaskFold) -> String {
    loop {
        let id = uuid::Uuid::new_v4().simple().to_string()[..ID_LEN].to_string();
        if !fold.id_taken(&id) {
            return id;
        }
    }
}

fn list_of(fold: &TaskFold, id: &str) -> Result<TaskList, TaskError> {
    fold.list(id)
        .cloned()
        .ok_or_else(|| TaskError::NoSuchList(id.to_string()))
}

fn task_of(fold: &TaskFold, id: &str) -> Result<Task, TaskError> {
    fold.task(id)
        .cloned()
        .ok_or_else(|| TaskError::NoSuchTask(id.to_string()))
}

/// `raw` trimmed: non-empty, at most `max` characters, no control character.
fn checked(what: &str, raw: &str, max: usize) -> Result<String, TaskError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(TaskError::Invalid(format!("the {what} is empty")));
    }
    if text.chars().count() > max {
        return Err(TaskError::Invalid(format!(
            "the {what} is longer than {max} characters"
        )));
    }
    if text.chars().any(char::is_control) {
        return Err(TaskError::Invalid(format!(
            "the {what} holds a control character"
        )));
    }
    Ok(text.to_string())
}

/// [`checked`] for an optional field; an empty value is absent.
fn optional(what: &str, raw: Option<String>, max: usize) -> Result<Option<String>, TaskError> {
    match raw {
        Some(text) if !text.trim().is_empty() => checked(what, &text, max).map(Some),
        _ => Ok(None),
    }
}

/// A due date: `YYYY-MM-DD`, or an RFC 3339 date-time with an offset.
fn checked_due(raw: &str) -> Result<String, TaskError> {
    let text = raw.trim();
    let valid = NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
        || DateTime::parse_from_rfc3339(text).is_ok();
    if !valid {
        return Err(TaskError::Invalid(format!(
            "`{text}` is not a due date; give YYYY-MM-DD or an RFC 3339 time"
        )));
    }
    Ok(text.to_string())
}
