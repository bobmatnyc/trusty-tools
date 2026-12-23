//! Folded lists and tasks, and the one access rule (#13437).
//!
//! Why: every reader (the CLI, the ask tool) and every writer must apply the
//! same rule, so it lives on the folded list and nowhere else.
//! What: [`TaskFold::from_records`] folds the store's lines in order.
//! [`TaskList::can_read`]: the owner, the target unless the list is
//! assistant-private, or a share. [`TaskList::can_write`]: the owner or an
//! edit share. An assignee is never consulted. A list the caller cannot read
//! resolves to [`TaskError::NoSuchList`], the same as a missing one.
//! Test: `super::tests::access_tests` — the whole module.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::TaskError;
use super::principal::Principal;
use super::record::{ShareLevel, TaskRecord, TaskStatus};

/// One list, folded from its records.
/// Test: `super::tests::access_tests::a_target_reads_but_cannot_edit_without_a_share`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskList {
    pub id: String,
    pub name: String,
    pub owner: Principal,
    pub target: Option<Principal>,
    pub creator: Principal,
    /// The assistant instance whose store holds the list.
    pub acting_assistant: String,
    /// Where the list came from (a conversation or message), when known.
    pub source: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Explicit shares, by principal.
    pub shares: BTreeMap<Principal, ShareLevel>,
    pub archived: bool,
}

impl TaskList {
    /// Whether the list is an assistant's own: its target does not read it
    /// until it is shared.
    pub fn is_assistant_private(&self) -> bool {
        self.owner.is_assistant()
    }

    /// Whether `who` may read the list and its tasks.
    ///
    /// What: the owner; the target, unless [`Self::is_assistant_private`];
    /// or a principal holding any share. An assignee gets nothing.
    /// Test: `super::tests::access_tests::a_target_reads_but_cannot_edit_without_a_share`,
    /// `super::tests::access_tests::an_assistant_list_is_private_until_shared`,
    /// `super::tests::access_tests::assigning_adds_no_read_access`.
    pub fn can_read(&self, who: &Principal) -> bool {
        &self.owner == who
            || (self.target.as_ref() == Some(who) && !self.is_assistant_private())
            || self.shares.contains_key(who)
    }

    /// Whether `who` may add or change tasks: the owner or an edit share.
    /// Test: `super::tests::access_tests::a_share_grants_exactly_that_principal`.
    pub fn can_write(&self, who: &Principal) -> bool {
        &self.owner == who || self.shares.get(who) == Some(&ShareLevel::Edit)
    }
}

/// One task, folded from its records.
/// Test: `super::tests::store_tests::a_new_store_instance_reads_the_same_fold`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Task {
    pub id: String,
    pub list: String,
    pub title: String,
    pub description: Option<String>,
    pub due: Option<String>,
    pub state: TaskStatus,
    pub creator: Principal,
    pub acting_assistant: String,
    /// Data only; see [`TaskList::can_read`].
    pub assignee: Option<Principal>,
    pub source: Option<String>,
    /// Starts at 1; every change adds one.
    pub rev: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Who made the last change.
    pub last_by: Principal,
    /// The creator's idempotency key, when the add gave one.
    #[serde(skip)]
    pub idem: Option<String>,
    /// Position of the task's `task_created` record among the fold's tasks;
    /// breaks a `created_at` tie in file order. See #13437.
    #[serde(skip)]
    pub seq: usize,
}

/// Every list and task in one store.
/// Test: `super::tests::store_tests` — the whole module.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskFold {
    lists: BTreeMap<String, TaskList>,
    tasks: BTreeMap<String, Task>,
}

impl TaskFold {
    /// Fold `records` in file order.
    ///
    /// What: a `*_created` record for a known id is ignored, and a task whose
    /// list is unknown is dropped. A change to an unknown list or task changes
    /// nothing. An edit sets the revision it carries; a state or assignee
    /// change adds one.
    /// Test: `super::tests::store_tests::a_new_store_instance_reads_the_same_fold`.
    pub fn from_records(records: &[TaskRecord]) -> Self {
        let mut fold = Self::default();
        for record in records {
            fold.apply(record);
        }
        fold
    }

    fn apply(&mut self, record: &TaskRecord) {
        match record {
            TaskRecord::ListCreated {
                id,
                at,
                name,
                owner,
                target,
                creator,
                acting_assistant,
                source,
                ..
            } => {
                self.lists.entry(id.clone()).or_insert_with(|| TaskList {
                    id: id.clone(),
                    name: name.clone(),
                    owner: owner.clone(),
                    target: target.clone(),
                    creator: creator.clone(),
                    acting_assistant: acting_assistant.clone(),
                    source: source.clone(),
                    created_at: *at,
                    shares: BTreeMap::new(),
                    archived: false,
                });
            }
            TaskRecord::ListShared {
                id, with, level, ..
            } => {
                if let Some(list) = self.lists.get_mut(id) {
                    list.shares.insert(with.clone(), *level);
                }
            }
            TaskRecord::ListUnshared { id, with, .. } => {
                if let Some(list) = self.lists.get_mut(id) {
                    list.shares.remove(with);
                }
            }
            TaskRecord::ListArchived { id, .. } => {
                if let Some(list) = self.lists.get_mut(id) {
                    list.archived = true;
                }
            }
            TaskRecord::TaskCreated {
                id,
                list,
                at,
                title,
                description,
                due,
                creator,
                acting_assistant,
                assignee,
                source,
                idem,
                ..
            } => {
                if !self.lists.contains_key(list) {
                    return;
                }
                // Tasks are never removed, so the count is the file position.
                let seq = self.tasks.len();
                self.tasks.entry(id.clone()).or_insert_with(|| Task {
                    id: id.clone(),
                    list: list.clone(),
                    title: title.clone(),
                    description: description.clone(),
                    due: due.clone(),
                    state: TaskStatus::Open,
                    creator: creator.clone(),
                    acting_assistant: acting_assistant.clone(),
                    assignee: assignee.clone(),
                    source: source.clone(),
                    rev: 1,
                    created_at: *at,
                    updated_at: *at,
                    last_by: creator.clone(),
                    idem: idem.clone(),
                    seq,
                });
            }
            TaskRecord::TaskEdited { .. }
            | TaskRecord::TaskState { .. }
            | TaskRecord::TaskAssigned { .. } => self.apply_change(record),
        }
    }

    fn apply_change(&mut self, record: &TaskRecord) {
        let Some(task) = self.tasks.get_mut(record.id()) else {
            return;
        };
        match record {
            TaskRecord::TaskEdited {
                at,
                by,
                rev,
                title,
                description,
                due,
                ..
            } => {
                if let Some(title) = title {
                    task.title = title.clone();
                }
                if let Some(description) = description {
                    task.description = Some(description.clone()).filter(|d| !d.is_empty());
                }
                if let Some(due) = due {
                    task.due = Some(due.clone()).filter(|d| !d.is_empty());
                }
                task.rev = *rev;
                task.updated_at = *at;
                task.last_by = by.clone();
            }
            TaskRecord::TaskState { at, by, state, .. } => {
                task.state = *state;
                task.rev = task.rev.saturating_add(1);
                task.updated_at = *at;
                task.last_by = by.clone();
            }
            TaskRecord::TaskAssigned {
                at, by, assignee, ..
            } => {
                task.assignee = assignee.clone();
                task.rev = task.rev.saturating_add(1);
                task.updated_at = *at;
                task.last_by = by.clone();
            }
            _ => {}
        }
    }

    /// The list `id`, archived or not, whoever asks. For the store's own
    /// checks; a reader goes through [`Self::resolve_list`].
    pub fn list(&self, id: &str) -> Option<&TaskList> {
        self.lists.get(id)
    }

    /// The task `id`, whoever asks. For the store's own checks.
    pub fn task(&self, id: &str) -> Option<&Task> {
        self.tasks.get(id)
    }

    /// Whether `id` is used by a list or a task.
    pub fn id_taken(&self, id: &str) -> bool {
        self.lists.contains_key(id) || self.tasks.contains_key(id)
    }

    /// Every list `who` can read that is not archived, by name then id.
    /// Test: `super::tests::access_tests::lists_for_two_users_and_an_assistant_survive_reopen`.
    pub fn visible_lists(&self, who: &Principal) -> Vec<&TaskList> {
        let mut out: Vec<&TaskList> = self
            .lists
            .values()
            .filter(|l| !l.archived && l.can_read(who))
            .collect();
        out.sort_by(|a, b| (a.name.to_lowercase(), &a.id).cmp(&(b.name.to_lowercase(), &b.id)));
        out
    }

    /// The list `who` names by id or by name (any case).
    ///
    /// What: only [`Self::visible_lists`] are searched, so a list `who`
    /// cannot read is [`TaskError::NoSuchList`] exactly like a missing one.
    /// An id match wins; among name matches `who`'s own list wins; two or more
    /// others are [`TaskError::Invalid`].
    /// Test: `super::tests::access_tests::a_forbidden_list_reads_like_a_missing_one`.
    pub fn resolve_list(&self, who: &Principal, given: &str) -> Result<&TaskList, TaskError> {
        let visible = self.visible_lists(who);
        if let Some(list) = visible.iter().copied().find(|l| l.id == given) {
            return Ok(list);
        }
        let wanted = given.trim().to_lowercase();
        let named: Vec<&TaskList> = visible
            .into_iter()
            .filter(|l| l.name.to_lowercase() == wanted)
            .collect();
        if let Some(own) = named.iter().copied().find(|l| &l.owner == who) {
            return Ok(own);
        }
        match named.as_slice() {
            [] => Err(TaskError::NoSuchList(given.to_string())),
            [one] => Ok(*one),
            _ => Err(TaskError::Invalid(format!(
                "more than one list called `{given}` is shared with you; give its id"
            ))),
        }
    }

    /// The task `id` and its list, when `who` can read that list and it is
    /// not archived; otherwise [`TaskError::NoSuchTask`], missing or not.
    /// Test: `super::tests::access_tests::a_forbidden_list_reads_like_a_missing_one`.
    pub fn readable_task(
        &self,
        who: &Principal,
        id: &str,
    ) -> Result<(&Task, &TaskList), TaskError> {
        self.tasks
            .get(id)
            .and_then(|task| {
                self.lists
                    .get(&task.list)
                    .filter(|l| !l.archived && l.can_read(who))
                    .map(|list| (task, list))
            })
            .ok_or_else(|| TaskError::NoSuchTask(id.to_string()))
    }

    /// The tasks of list `id`, oldest first; a `created_at` tie goes in file
    /// order, never by the random id (#13437).
    /// Test: `crate::ask::tests::task_lists_tests::open_tasks_read_soonest_due_first_then_in_creation_order`.
    pub fn tasks_in(&self, id: &str) -> Vec<&Task> {
        let mut out: Vec<&Task> = self.tasks.values().filter(|t| t.list == id).collect();
        out.sort_by_key(|t| (t.created_at, t.seq));
        out
    }

    /// The task `creator` added with idempotency key `idem`, if any.
    pub fn by_idem(&self, creator: &Principal, idem: &str) -> Option<&Task> {
        self.tasks
            .values()
            .find(|t| &t.creator == creator && t.idem.as_deref() == Some(idem))
    }
}
