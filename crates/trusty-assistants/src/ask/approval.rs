//! The owner-approval gate for assistant writes (#12453).
//!
//! Why: an assistant may write outside its own calendar and task list (send
//! mail, edit a Workspace file, change the owner's events) only with the
//! owner's explicit permission for that one action. Write tools share this
//! gate; it registers no tool and executes nothing.
//! What: [`propose`] records a pending action — short id, kind, canonical
//! payload SHA-256, thread, instance, account, time and the exact text the
//! owner approves — in `<home>/stores/write_approvals.jsonl` (the locked,
//! append-only format of `crate::handoff::approvals`). A newer proposal of the
//! same kind in the same thread voids the older ones. The owner approves one
//! id with `ta approve <instance> <id> --yes` ([`owner_step`]), which records
//! the approval and executes nothing. [`permission`] is the one place that
//! decides whether permission exists: it consumes an approval once and fails
//! closed on every other path.
//!
//! Caller pattern (with `crate::ask::bound_account::forced_account`):
//! 1. `let account = forced_account(binding, assistant, provider)?;` — never
//!    an account from the model's arguments.
//! 2. `let ctx = ApprovalCtx { home, instance, thread_id, account };`
//! 3. No id yet: `propose(&ctx, kind, &payload)` and return its `display` and
//!    `id` to the model. With an id: `permission(&ctx, kind, &id, &payload)`
//!    with the tool's OWN action kind (never one from the model), then
//!    execute on `ctx.account` only on `Ok`.
//!
//! [`propose`], [`permission`] and [`owner_step`] block on an exclusive file
//! lock and sync their writes; an async caller runs them inside
//! `tokio::task::spawn_blocking`. The store file is created 0600 on unix.
//!
//! Test: `tests` (`src/ask/tests/approval_tests.rs`) — the whole module.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::assistants::home::STORES_DIR;
use crate::handoff::ledger::{JsonlRecord, LockedJsonl, now};

/// File name of the write-approval store inside the home's `stores/` dir.
pub const WRITE_APPROVALS_FILE: &str = "write_approvals.jsonl";

/// Record format version written by this build.
pub const WRITE_APPROVAL_RECORD_VERSION: u32 = 1;

/// Who is asking, where, and on which account.
///
/// `home` is the instance home directory; `account` must come from
/// `crate::ask::bound_account::forced_account`, never from the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalCtx {
    pub home: PathBuf,
    pub instance: String,
    pub thread_id: String,
    pub account: String,
}

/// A recorded, unexecuted write action awaiting the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAction {
    pub id: String,
    pub kind: String,
    /// Lower-case hex SHA-256 of the canonical payload JSON.
    pub payload_hash: String,
    /// The exact action the owner approves.
    pub display: String,
}

/// Permission for one action, already consumed: the caller executes it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    pub id: String,
    pub kind: String,
    pub account: String,
}

/// A proposal that was not recorded, or an owner step that recorded nothing.
#[derive(Debug, Error)]
pub enum ApprovalError {
    /// A required context field or the kind is blank.
    #[error("{field} is empty; nothing was proposed")]
    Empty { field: &'static str },
    /// The store could not be opened, read or written.
    #[error("the write-approval store could not be used: {reason}")]
    Store { reason: String },
    /// `ta approve --yes` on an action that can no longer be approved.
    #[error("write action `{id}` is {state}; nothing was approved")]
    NotOpen { id: String, state: &'static str },
}

/// Why [`permission`] refused. Every variant means: do not execute.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Refused {
    #[error("no write action with id `{id}` was proposed")]
    Missing { id: String },
    #[error("write action `{id}` was replaced by a newer proposal")]
    Voided { id: String },
    #[error("write action `{id}` was already used once")]
    Consumed { id: String },
    #[error("the owner has not approved write action `{id}`")]
    NotApproved { id: String },
    #[error("write action `{id}` belongs to another thread")]
    ThreadMismatch { id: String },
    #[error("write action `{id}` belongs to another instance")]
    InstanceMismatch { id: String },
    #[error("write action `{id}` was proposed for another account")]
    AccountMismatch { id: String },
    #[error("write action `{id}` was approved for another kind of action")]
    KindMismatch { id: String },
    #[error("the action differs from the one approved as `{id}`")]
    PayloadMismatch { id: String },
    #[error("the write-approval store could not be used: {reason}")]
    Store { reason: String },
}

/// One store line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rec", rename_all = "snake_case")]
enum WriteRecord {
    Proposed {
        v: u32,
        id: String,
        at: String,
        kind: String,
        payload_sha256: String,
        thread_id: String,
        instance: String,
        account: String,
        display: String,
    },
    Approved {
        v: u32,
        id: String,
        at: String,
    },
    Consumed {
        v: u32,
        id: String,
        at: String,
    },
}

impl JsonlRecord for WriteRecord {
    const VERSION: u32 = WRITE_APPROVAL_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::Proposed { v, .. } | Self::Approved { v, .. } | Self::Consumed { v, .. } => *v,
        }
    }
}

/// One id's proposal folded with its later lines.
#[derive(Debug, Clone)]
struct Entry {
    kind: String,
    payload_sha256: String,
    thread_id: String,
    instance: String,
    account: String,
    display: String,
    approved: bool,
    consumed: bool,
    voided: bool,
}

impl Entry {
    fn status(&self) -> &'static str {
        match (self.voided, self.consumed, self.approved) {
            (true, _, _) => "voided",
            (_, true, _) => "used",
            (_, _, true) => "approved",
            _ => "pending",
        }
    }
}

/// The store path under the instance home `home`. Touches no filesystem.
pub fn store_path(home: &Path) -> PathBuf {
    home.join(STORES_DIR).join(WRITE_APPROVALS_FILE)
}

/// Lower-case hex SHA-256 of `payload`'s canonical JSON (sorted object keys,
/// no whitespace), so key order never changes the hash.
/// Test: `tests::the_payload_hash_ignores_key_order`.
pub fn payload_hash(payload: &Value) -> String {
    let mut canonical = String::new();
    write_canonical(payload, &mut canonical);
    format!("{:x}", Sha256::digest(canonical.as_bytes()))
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key.as_str()], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

/// The owner-facing text: kind, account, then each payload field.
fn render(kind: &str, account: &str, payload: &Value) -> String {
    let mut out = format!("action: {kind}\naccount: {account}\n");
    match payload {
        Value::Object(map) => {
            for (key, value) in map {
                match value {
                    Value::String(s) if s.contains('\n') => out.push_str(&format!("{key}:\n{s}\n")),
                    Value::String(s) => out.push_str(&format!("{key}: {s}\n")),
                    other => out.push_str(&format!("{key}: {other}\n")),
                }
            }
        }
        other => out.push_str(&format!("payload: {other}\n")),
    }
    out
}

fn open_store(home: &Path) -> Result<LockedJsonl<WriteRecord>, String> {
    LockedJsonl::open_blocking(&store_path(home)).map_err(|e| e.to_string())
}

/// Fold every line into per-id entries. A proposal voids the open proposal
/// before it with the same instance, thread and kind; a reused id voids the
/// first one and records nothing new (fail closed).
fn fold(records: &[WriteRecord]) -> HashMap<String, Entry> {
    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut latest: HashMap<(String, String, String), String> = HashMap::new();
    for record in records {
        match record {
            WriteRecord::Proposed {
                id,
                kind,
                payload_sha256,
                thread_id,
                instance,
                account,
                display,
                ..
            } => {
                if let Some(dup) = entries.get_mut(id) {
                    dup.voided = true;
                    continue;
                }
                let slot = (instance.clone(), thread_id.clone(), kind.clone());
                if let Some(older) = latest.insert(slot, id.clone())
                    && let Some(entry) = entries.get_mut(&older)
                {
                    entry.voided = true;
                }
                entries.insert(
                    id.clone(),
                    Entry {
                        kind: kind.clone(),
                        payload_sha256: payload_sha256.clone(),
                        thread_id: thread_id.clone(),
                        instance: instance.clone(),
                        account: account.clone(),
                        display: display.clone(),
                        approved: false,
                        consumed: false,
                        voided: false,
                    },
                );
            }
            WriteRecord::Approved { id, .. } => {
                if let Some(entry) = entries.get_mut(id) {
                    entry.approved = true;
                }
            }
            WriteRecord::Consumed { id, .. } => {
                if let Some(entry) = entries.get_mut(id) {
                    entry.consumed = true;
                }
            }
        }
    }
    entries
}

/// Record a pending write action. Never executes it.
///
/// Why: a write tool's first call; the owner must see the exact action.
/// What: refuses a blank kind, instance, thread or account. Under the store
/// lock, an open proposal with the same instance, thread, kind, account and
/// payload hash is returned as is (a retried tool call keeps its id and any
/// approval). Otherwise mints `wa-<10 hex>` and appends one `proposed` line,
/// which voids the older proposal of that kind in that thread.
/// Test: `tests::an_approved_action_is_permitted_once`,
/// `tests::the_same_proposal_keeps_its_id_and_approval`,
/// `tests::a_newer_proposal_voids_the_older_one`.
pub fn propose(
    ctx: &ApprovalCtx,
    kind: &str,
    payload: &Value,
) -> Result<PendingAction, ApprovalError> {
    for (field, value) in [
        ("kind", kind),
        ("instance", ctx.instance.as_str()),
        ("thread id", ctx.thread_id.as_str()),
        ("account", ctx.account.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(ApprovalError::Empty { field });
        }
    }
    let store = |reason| ApprovalError::Store { reason };
    let payload_hash = payload_hash(payload);
    let mut log = open_store(&ctx.home).map_err(store)?;
    let entries = fold(log.records());
    let open = entries.iter().find(|(_, e)| {
        !e.voided
            && !e.consumed
            && e.instance == ctx.instance
            && e.thread_id == ctx.thread_id
            && e.kind == kind
            && e.account == ctx.account
            && e.payload_sha256 == payload_hash
    });
    if let Some((id, entry)) = open {
        return Ok(PendingAction {
            id: id.clone(),
            kind: entry.kind.clone(),
            payload_hash,
            display: entry.display.clone(),
        });
    }
    let id = format!("wa-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
    if entries.contains_key(&id) {
        return Err(store(format!("id `{id}` already exists; propose again")));
    }
    let display = render(kind, &ctx.account, payload);
    log.append(WriteRecord::Proposed {
        v: WRITE_APPROVAL_RECORD_VERSION,
        id: id.clone(),
        at: now(),
        kind: kind.to_string(),
        payload_sha256: payload_hash.clone(),
        thread_id: ctx.thread_id.clone(),
        instance: ctx.instance.clone(),
        account: ctx.account.clone(),
        display: display.clone(),
    })
    .map_err(|e| store(e.to_string()))?;
    Ok(PendingAction {
        id,
        kind: kind.to_string(),
        payload_hash,
        display,
    })
}

/// Whether the owner permitted write action `id` of `kind` with exactly
/// `payload`; consumes that permission.
///
/// Why: the ONE place that decides where permission comes from. Today the
/// source is the owner's `ta approve <instance> <id> --yes` ([`owner_step`]);
/// a later ruling (a typed yes in the thread) changes only this body.
/// What: under the store lock, refuses a missing, voided or used id; a
/// thread, instance, account or kind other than the proposal's; a payload
/// whose canonical hash differs; an id the owner has not approved; and an
/// unreadable store or corrupt line. Only then appends `consumed` and returns
/// [`Approved`]; a failed append is a refusal. Blocks on the store lock.
/// Test: `tests::an_approved_action_is_permitted_once`,
/// `tests::an_unapproved_action_is_refused`,
/// `tests::an_approval_in_another_thread_or_instance_is_refused`,
/// `tests::a_changed_payload_is_refused`, `tests::an_account_mismatch_is_refused`,
/// `tests::an_approval_for_another_kind_is_refused_and_not_consumed`,
/// `tests::concurrent_permission_calls_grant_exactly_one`,
/// `tests::a_newer_proposal_voids_the_older_one`,
/// `tests::a_corrupt_store_line_is_refused`, `tests::an_unreadable_store_is_refused`.
pub fn permission(
    ctx: &ApprovalCtx,
    kind: &str,
    id: &str,
    payload: &Value,
) -> Result<Approved, Refused> {
    let store = |reason| Refused::Store { reason };
    let mut log = open_store(&ctx.home).map_err(store)?;
    let entries = fold(log.records());
    let id = id.to_string();
    let Some(entry) = entries.get(&id) else {
        return Err(Refused::Missing { id });
    };
    let refusal = if entry.voided {
        Some(Refused::Voided { id: id.clone() })
    } else if entry.consumed {
        Some(Refused::Consumed { id: id.clone() })
    } else if entry.instance != ctx.instance {
        Some(Refused::InstanceMismatch { id: id.clone() })
    } else if entry.thread_id != ctx.thread_id {
        Some(Refused::ThreadMismatch { id: id.clone() })
    } else if entry.account != ctx.account {
        Some(Refused::AccountMismatch { id: id.clone() })
    } else if entry.kind != kind {
        Some(Refused::KindMismatch { id: id.clone() })
    } else if entry.payload_sha256 != payload_hash(payload) {
        Some(Refused::PayloadMismatch { id: id.clone() })
    } else if !entry.approved {
        Some(Refused::NotApproved { id: id.clone() })
    } else {
        None
    };
    if let Some(refused) = refusal {
        return Err(refused);
    }
    let approved = Approved {
        id: id.clone(),
        kind: entry.kind.clone(),
        account: entry.account.clone(),
    };
    log.append(WriteRecord::Consumed {
        v: WRITE_APPROVAL_RECORD_VERSION,
        id,
        at: now(),
    })
    .map_err(|e| store(e.to_string()))?;
    Ok(approved)
}

/// `ta approve <instance> <id> [--yes]` for a write action.
///
/// Why: the owner sees the exact action before approving it; approving never
/// executes it — the tool's next call does, after [`permission`].
/// What: `Ok(None)` when the store does not exist or holds no `id` (the
/// caller treats `id` as a handoff key). Without `yes`, returns the action's
/// id, status and display text and records nothing. With `yes`, refuses an
/// action of another instance, a voided or used one; otherwise appends one
/// `approved` line (none when already approved).
/// Test: `tests::approve_without_yes_records_nothing`,
/// `tests::an_approved_action_is_permitted_once`,
/// `tests::an_unknown_id_falls_through_to_handoff_keys`.
pub fn owner_step(
    home: &Path,
    instance: &str,
    id: &str,
    yes: bool,
) -> Result<Option<String>, ApprovalError> {
    let path = store_path(home);
    if !path.exists() {
        return Ok(None);
    }
    let store = |reason| ApprovalError::Store { reason };
    let mut log = open_store(home).map_err(store)?;
    let Some(entry) = fold(log.records()).remove(id) else {
        return Ok(None);
    };
    let bin = env!("TA_BIN_NAME");
    if !yes {
        return Ok(Some(format!(
            "id: {id}\nthread: {thread}\nstatus: {status}\n{display}\n\
             Nothing was approved. To approve this one action, re-run with --yes: \
             {bin} approve {instance} {id} --yes\n",
            thread = entry.thread_id,
            status = entry.status(),
            display = entry.display,
        )));
    }
    let id = id.to_string();
    if entry.instance != instance {
        return Err(ApprovalError::NotOpen {
            id,
            state: "another instance's",
        });
    }
    if entry.voided || entry.consumed {
        return Err(ApprovalError::NotOpen {
            id,
            state: entry.status(),
        });
    }
    if !entry.approved {
        log.append(WriteRecord::Approved {
            v: WRITE_APPROVAL_RECORD_VERSION,
            id: id.clone(),
            at: now(),
        })
        .map_err(|e| store(e.to_string()))?;
    }
    Ok(Some(format!(
        "approved `{id}`. Nothing was executed; the assistant performs it once on its next call.\n"
    )))
}

#[cfg(test)]
#[path = "tests/approval_tests.rs"]
mod tests;
