//! The owner-approval gate for assistant writes (#12453).
//!
//! Why: an assistant may write outside its own calendar and task list (send
//! mail, edit a Workspace file, change the owner's events) only with the
//! owner's explicit permission for that one action: a typed yes in the same
//! chat thread. Write tools share this gate; it registers no tool and
//! executes nothing.
//! What: [`propose`] records a pending action — short id, kind, canonical
//! payload SHA-256, thread, instance, account, time, the exact text the owner
//! approves, and where the thread's owner turns stood — in
//! `<home>/stores/write_approvals.jsonl` (the locked, append-only format of
//! `crate::handoff::approvals`). A newer proposal of ANY kind in the same
//! thread voids the older ones, so a yes never has to choose between actions.
//! [`permission`] is the one place that decides whether permission exists:
//! the first owner turn after the proposal ([`super::owner_turns`]) must be a
//! yes ([`super::owner_turns::is_yes`]); it consumes that permission once and
//! fails closed on every other path.
//!
//! Display rule: a display line that starts with `| ` is a line of the value
//! of the nearest field line above it; every other line is a field line.
//! Escape rule: a control (other than LF, tab and the CR of a CRLF), bidi or
//! zero-width character, or any other that renders as nothing (#13600), is
//! shown as `\u{HEX}`, a line break among them then ending the line; a value's own backslash before `u{` is shown as `\u{5c}`,
//! so every `\u{` outside a quoted key is an escape.
//!
//! Caller pattern (with `crate::ask::bound_account::forced_account`):
//! 1. `let account = forced_account(binding, assistant, provider)?;` — never
//!    an account from the model's arguments.
//! 2. `let turn = AskTurn::current_or(ask_thread_id(instance_id));` — the ask
//!    engine's thread and the owner's current message, read on the async
//!    task (a `spawn_blocking` or spawned task does not see it; the fallback
//!    turn is refused by the gate).
//!    Tests reach an engine turn with `super::owner_turns::test_support`.
//! 3. `let ctx = ApprovalCtx { home, instance, turn, account };`
//! 4. No id yet: `propose(&ctx, kind, &payload)` and return its `display` and
//!    `id` to the model, which shows it and asks the owner to reply `yes`.
//!    With an id: `permission(&ctx, kind, &id, &payload)` with the tool's OWN
//!    action kind (never one from the model), then execute on `ctx.account`
//!    only on `Ok`.
//!
//! [`propose`] and [`permission`] block on an exclusive file lock and sync
//! their writes; an async caller runs them inside
//! `tokio::task::spawn_blocking`. The store file is created 0600 on unix.
//!
//! Test: `tests` (`src/ask/tests/approval_tests.rs`) — the whole module.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

pub use super::owner_turns::AskTurn;
use super::owner_turns::{AskOrigin, answer_words, is_yes, owner_turns};
use crate::assistants::home::STORES_DIR;
use crate::handoff::ledger::{JsonlRecord, LockedJsonl, now};
use crate::handoff::proof::ApprovalProof;

// #12453: the display rule lives beside this file (SLOC cap).
#[path = "approval_display.rs"]
mod display;
pub(crate) use display::escaped;
pub use display::pending_block;
use display::render;

// #13600: the open action an owner's yes answers (SLOC cap).
#[path = "approval_answer.rs"]
mod answer;
pub(crate) use answer::answered_by;

// #12975: the presence step of an owner chat grant lives beside this file.
#[path = "approval_presence.rs"]
pub(crate) mod presence;

// The facts the presence dialog shows live beside this file (SLOC cap).
#[path = "approval_prompt.rs"]
pub(crate) mod prompt;

// #13321: how a grant was given lives beside this file (SLOC cap).
#[path = "approval_grant.rs"]
pub(crate) mod grant;
use grant::{Grant, SessionGrant, needs_presence};

/// File name of the write-approval store inside the home's `stores/` dir.
pub const WRITE_APPROVALS_FILE: &str = "write_approvals.jsonl";

/// Record format version written by this build.
pub const WRITE_APPROVAL_RECORD_VERSION: u32 = 1;

/// Who is asking, in which chat turn, and on which account.
///
/// `home` is the instance home directory; `turn` comes from
/// [`AskTurn::current_or`]; `account` must come from
/// `crate::ask::bound_account::forced_account`, never from the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalCtx {
    pub home: PathBuf,
    pub instance: String,
    pub turn: AskTurn,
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

/// A proposal that was not recorded.
#[derive(Debug, Error)]
pub enum ApprovalError {
    /// A required context field or the kind is blank.
    #[error("{field} is empty; nothing was proposed")]
    Empty { field: &'static str },
    /// The store could not be opened, read or written.
    #[error("the write-approval store could not be used: {reason}")]
    Store { reason: String },
    /// The thread's owner turns could not be read.
    #[error("the chat thread could not be read: {reason}; nothing was proposed")]
    Thread { reason: String },
    /// The call did not run inside an ask engine turn.
    #[error("this call is not part of an ask turn; nothing was proposed")]
    NotInTurn,
    /// #12453: the ask did not come through an owner channel.
    #[error("this ask did not come from the owner's channel; nothing was proposed")]
    NotOwnerChannel,
    /// #12975: the turn runs an action the owner already approved.
    #[error("this turn runs an action the owner already approved; nothing was proposed")]
    ApprovedRun,
    /// #13600: an action of another kind already waits in this turn.
    #[error("another action already waits for the owner's yes; nothing was proposed")]
    AnotherWaits,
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
    #[error("the owner has not replied `yes` to write action `{id}` in this thread")]
    NotApproved { id: String },
    #[error("the owner's messages after write action `{id}` are not a single yes")]
    Interrupted { id: String },
    #[error("the thread no longer holds the turn write action `{id}` was proposed in")]
    ThreadChanged { id: String },
    #[error("write action `{id}` belongs to another thread")]
    ThreadMismatch { id: String },
    #[error("write action `{id}` belongs to another instance")]
    InstanceMismatch { id: String },
    #[error("write action `{id}` was proposed for another account")]
    AccountMismatch { id: String },
    #[error("write action `{id}` was proposed for another kind of action")]
    KindMismatch { id: String },
    #[error("the action differs from the one proposed as `{id}`")]
    PayloadMismatch { id: String },
    #[error("the write-approval store could not be used: {reason}")]
    Store { reason: String },
    #[error("the chat thread could not be read: {reason}")]
    ThreadStore { reason: String },
    #[error("this call is not part of an ask turn; write action `{id}` was not run")]
    NotInTurn { id: String },
    /// #12453: a yes from outside the owner's channel never grants.
    #[error("this ask did not come from the owner's channel; write action `{id}` was not run")]
    NotOwnerChannel { id: String },
    /// #12975: an owner chat turn's grant got no valid presence proof.
    #[error("write action `{id}` was not approved at this Mac: {reason}; propose it again")]
    Presence { id: String, reason: String },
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
        /// How many owner turns the thread held, the current one included.
        owner_turns: usize,
        /// SHA-256 of the last of those turns; `None` when there were none.
        anchor_sha256: Option<String>,
        /// #13600: the payload itself, for a kind the engine carries out and
        /// for the facts the presence dialog shows; an older reader ignores
        /// it, and its lines have none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
    },
    Consumed {
        v: u32,
        id: String,
        at: String,
        /// #12975: the presence proof of an owner chat grant; absent for a
        /// typed grant, and ignored by an older reader.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<ApprovalProof>,
        /// #13321: an owner chat yes granted with no presence step: its
        /// origin and the unlock evidence that reached the daemon. Absent
        /// otherwise, and ignored by an older reader.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SessionGrant>,
    },
}

impl JsonlRecord for WriteRecord {
    const VERSION: u32 = WRITE_APPROVAL_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::Proposed { v, .. } | Self::Consumed { v, .. } => *v,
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
    owner_turns: usize,
    anchor_sha256: Option<String>,
    payload: Option<Value>,
    consumed: bool,
    voided: bool,
}

/// Where a thread's owner turns stand: their count and the last one's hash.
fn position(turns: &[String]) -> (usize, Option<String>) {
    (turns.len(), turns.last().map(|t| sha256_hex(t.as_bytes())))
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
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
    sha256_hex(canonical.as_bytes())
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

fn open_store(home: &Path) -> Result<LockedJsonl<WriteRecord>, String> {
    LockedJsonl::open_blocking(&store_path(home)).map_err(|e| e.to_string())
}

/// Fold every line into per-id entries. A proposal voids the open proposal
/// before it with the same instance and thread, whatever its kind; a reused
/// id voids the first one and records nothing new (fail closed).
fn fold(records: &[WriteRecord]) -> HashMap<String, Entry> {
    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut latest: HashMap<(String, String), String> = HashMap::new();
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
                owner_turns,
                anchor_sha256,
                payload,
                ..
            } => {
                if let Some(dup) = entries.get_mut(id) {
                    dup.voided = true;
                    continue;
                }
                // #12453: one open action per thread, so a bare yes has one target.
                let slot = (instance.clone(), thread_id.clone());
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
                        owner_turns: *owner_turns,
                        anchor_sha256: anchor_sha256.clone(),
                        payload: payload.clone(),
                        consumed: false,
                        voided: false,
                    },
                );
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
/// What: refuses a turn the engine did not make ([`ApprovalError::NotInTurn`]),
/// a turn not from an owner channel ([`ApprovalError::NotOwnerChannel`]),
/// #12975: an approved-action run ([`ApprovalError::ApprovedRun`]), all
/// before the store is opened; a blank kind, instance, thread or account, and a thread
/// whose owner turns cannot be read ([`ApprovalError::Thread`]). Under the
/// store lock, an open proposal with the same instance, thread, kind, account,
/// payload hash and owner-turn position is returned as is (a retried call in
/// the same turn keeps its id). Otherwise mints `wa-<10 hex>` and appends one
/// `proposed` line holding that position, which voids every older open
/// proposal in the thread.
/// Test: `tests::a_bare_yes_after_the_draft_is_permitted_once`,
/// `tests::a_turn_not_from_the_engine_can_neither_propose_nor_grant`,
/// `tests::a_turn_off_the_owner_channel_can_neither_propose_nor_grant`,
/// `tests::the_same_proposal_in_the_same_turn_keeps_its_id`,
/// `tests::a_newer_proposal_voids_the_older_one`,
/// `tests::a_newer_proposal_of_another_kind_voids_the_older_one`,
/// `crate::ask::tests::chat_owner_presence_tests::run_approved_cannot_record_a_new_proposal`,
/// `crate::ask::tests::chat_owner_presence_tests::a_cli_owner_turn_can_still_propose`.
pub fn propose(
    ctx: &ApprovalCtx,
    kind: &str,
    payload: &Value,
) -> Result<PendingAction, ApprovalError> {
    propose_shown(ctx, kind, payload, None)
}

/// [`propose`]; with `shown`, for a kind the engine itself carries out.
///
/// Why: #13439 — a forget's payload names drawer ids, which tell the owner
/// nothing; he approves the memories' text. #13600: the engine runs a yes
/// without the model, so it needs the payload back.
/// What: the binding is unchanged: the hash, and so [`permission`], cover
/// `payload` alone, and the line stores it for [`answered_by`] and the
/// presence dialog. With `shown` the stored display is [`render`] of it under
/// the same display and escape rules. #13600: such a proposal never cancels an action of another
/// kind proposed in the same turn ([`ApprovalError::AnotherWaits`]).
/// Test: `crate::ask::tests::memory_forget_tests::approving_the_shown_memories_deletes_exactly_those`,
/// `crate::ask::tests::memory_change_tests::a_mail_waiting_in_the_same_turn_is_not_cancelled`.
pub(crate) fn propose_shown(
    ctx: &ApprovalCtx,
    kind: &str,
    payload: &Value,
    shown: Option<&Value>,
) -> Result<PendingAction, ApprovalError> {
    if !ctx.turn.from_engine() {
        return Err(ApprovalError::NotInTurn);
    }
    // #12453: only an owner channel's turn may propose.
    if !ctx.turn.owner_channel() {
        return Err(ApprovalError::NotOwnerChannel);
    }
    // #12975: an approved-action run never records a new proposal.
    if ctx.turn.approved_run() {
        return Err(ApprovalError::ApprovedRun);
    }
    for (field, value) in [
        ("kind", kind),
        ("instance", ctx.instance.as_str()),
        ("thread id", ctx.turn.thread_id()),
        ("account", ctx.account.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(ApprovalError::Empty { field });
        }
    }
    let store = |reason| ApprovalError::Store { reason };
    let payload_hash = payload_hash(payload);
    let mut log = open_store(&ctx.home).map_err(store)?;
    let turns = owner_turns(&ctx.home, &ctx.instance, &ctx.turn)
        .map_err(|reason| ApprovalError::Thread { reason })?;
    let (count, anchor) = position(&turns);
    let entries = fold(log.records());
    let waits = |e: &Entry| {
        !e.voided
            && !e.consumed
            && e.instance == ctx.instance
            && e.thread_id == ctx.turn.thread_id()
            && e.owner_turns == count
            && e.anchor_sha256 == anchor
    };
    // #13600: under the lock, so no proposal can slip in between.
    if shown.is_some() && entries.values().any(|e| waits(e) && e.kind != kind) {
        return Err(ApprovalError::AnotherWaits);
    }
    let open = entries.iter().find(|(_, e)| {
        waits(e) && e.kind == kind && e.account == ctx.account && e.payload_sha256 == payload_hash
    });
    if let Some((id, entry)) = open {
        // #12453 control 5: every owner propose is audited, a retry included.
        super::owner_audit::proposed(ctx, kind, id, true);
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
    // #13439: rendered from `shown`; the hash above is of `payload`.
    let display = render(kind, &ctx.account, shown.unwrap_or(payload));
    log.append(WriteRecord::Proposed {
        v: WRITE_APPROVAL_RECORD_VERSION,
        id: id.clone(),
        at: now(),
        kind: kind.to_string(),
        payload_sha256: payload_hash.clone(),
        thread_id: ctx.turn.thread_id().to_string(),
        instance: ctx.instance.clone(),
        account: ctx.account.clone(),
        display: display.clone(),
        owner_turns: count,
        anchor_sha256: anchor,
        payload: Some(payload.clone()),
    })
    .map_err(|e| store(e.to_string()))?;
    // #12453 control 5: audited once the proposal is durable.
    super::owner_audit::proposed(ctx, kind, &id, false);
    Ok(PendingAction {
        id,
        kind: kind.to_string(),
        payload_hash,
        display,
    })
}

/// The open action proposed in `turn`: the one a yes as the thread's next
/// owner turn would grant, with the display the store holds.
///
/// Why: the owner must read the stored action, not the model's retelling.
/// What: `None` when the store file does not exist (nothing is created).
/// Otherwise, under the store lock, the not voided, not consumed proposal of
/// `instance` and `turn`'s thread whose owner-turn position is the thread's
/// position now. A newer proposal voids the older ones, so there is at most
/// one. Errors as [`propose`] reports them.
/// Test: `super::tests::mail_tests::the_answer_shows_the_stored_pending_action_whatever_the_model_says`.
pub fn pending_in_turn(
    home: &Path,
    instance: &str,
    turn: &AskTurn,
) -> Result<Option<PendingAction>, ApprovalError> {
    // See #12453: a metadata error is an error, never "no pending action".
    let exists = store_path(home)
        .try_exists()
        .map_err(|e| ApprovalError::Store {
            reason: e.to_string(),
        })?;
    if !exists {
        return Ok(None);
    }
    let log = open_store(home).map_err(|reason| ApprovalError::Store { reason })?;
    let turns =
        owner_turns(home, instance, turn).map_err(|reason| ApprovalError::Thread { reason })?;
    let (count, anchor) = position(&turns);
    let entries = fold(log.records());
    Ok(entries
        .into_iter()
        .find(|(_, e)| {
            !e.voided
                && !e.consumed
                && e.instance == instance
                && e.thread_id == turn.thread_id()
                && e.owner_turns == count
                && e.anchor_sha256 == anchor
        })
        .map(|(id, e)| PendingAction {
            id,
            kind: e.kind,
            payload_hash: e.payload_sha256,
            display: e.display,
        }))
}

/// Whether an open action of `turn`'s thread is anchored at `turn` or at the
/// owner turn just before it.
///
/// Why: #13309 — a plain-ask turn left out of `ask-turns.jsonl` must not move
/// a proposal's owner-turn position: a proposing turn left out makes the
/// owner's yes miss it, and an interrupting turn left out lets a later yes
/// grant a proposal the owner moved past.
/// What: `false` when the store file does not exist (nothing is created).
/// Otherwise, under the store lock, `true` when a not voided, not consumed
/// proposal of `instance` and the thread was made at this position or the
/// one before it, with the anchor the turns before it still give. Errors as
/// [`pending_in_turn`] reports them.
/// Test: `super::tests::turn_left_out_tests::a_failed_turn_at_an_open_proposal_is_still_logged`.
pub fn open_at_turn(home: &Path, instance: &str, turn: &AskTurn) -> Result<bool, ApprovalError> {
    let exists = store_path(home)
        .try_exists()
        .map_err(|e| ApprovalError::Store {
            reason: e.to_string(),
        })?;
    if !exists {
        return Ok(false);
    }
    let log = open_store(home).map_err(|reason| ApprovalError::Store { reason })?;
    let turns =
        owner_turns(home, instance, turn).map_err(|reason| ApprovalError::Thread { reason })?;
    let len = turns.len();
    Ok(fold(log.records()).values().any(|e| {
        !e.voided
            && !e.consumed
            && e.instance == instance
            && e.thread_id == turn.thread_id()
            && (e.owner_turns == len || e.owner_turns + 1 == len)
            && turns
                .get(..e.owner_turns)
                .is_some_and(|before| position(before).1 == e.anchor_sha256)
    }))
}

/// Whether the owner permitted write action `id` of `kind` with exactly
/// `payload`; consumes that permission.
///
/// Why: the ONE place that decides where permission comes from: the owner's
/// typed yes in the same thread, as the first owner turn after the proposal.
/// A yes grants only while it is the latest owner turn in the thread.
/// What: refuses a turn the engine did not make ([`Refused::NotInTurn`])
/// and a turn not from an owner channel ([`Refused::NotOwnerChannel`]).
/// Under the store lock, refuses a missing, voided or used id; a
/// thread, instance, account or kind other than the proposal's; a payload
/// whose canonical hash differs; an unreadable store or corrupt line. Then
/// reads the thread's owner turns ([`super::owner_turns`]; unreadable →
/// [`Refused::ThreadStore`]): fewer than at the proposal, or a different turn
/// where the proposal's turn stood → [`Refused::ThreadChanged`]; no owner turn
/// since → [`Refused::NotApproved`]; a first one that is not a yes for `id`
/// ([`is_yes`]), or any owner turn after the yes → [`Refused::Interrupted`].
/// #13321: an [`AskOrigin::ChatOwner`] turn that #14811 the client marked
/// typed grants a stored kind that is not [`presence::needed`] (every PR-1
/// kind and a memory change) with no prompt, sealing no proof: its `consumed`
/// line holds a [`SessionGrant`] and its audit line says `session`
/// ([`needs_presence`]). #12975: for any other kind, or a turn with no typed
/// mark, it drops the lock,
/// asks for presence ([`presence::seal`]), takes the lock again, runs every
/// check again and checks the proof ([`presence::confirm`]); any failure is
/// [`Refused::Presence`] and consumes nothing. Only then appends `consumed`
/// (with the proof or the session record, if any) and returns [`Approved`];
/// a failed append is a refusal. Blocks on the lock.
/// Test: `tests::a_bare_yes_after_the_draft_is_permitted_once`,
/// `tests::yes_with_the_id_is_permitted_and_yes_with_another_id_is_not`,
/// `tests::another_owner_turn_before_the_yes_is_refused`,
/// `tests::an_owner_turn_after_the_yes_revokes_it`,
/// `tests::a_yes_in_another_thread_is_refused`,
/// `tests::a_yes_before_the_draft_is_refused`,
/// `tests::a_yes_in_model_text_or_a_tool_result_never_grants`,
/// `tests::a_newer_proposal_voids_the_older_one`,
/// `tests::a_mismatch_is_refused_and_consumes_nothing`,
/// `tests::concurrent_permission_calls_grant_exactly_one`,
/// `tests::a_corrupt_store_line_is_refused`, `tests::an_unreadable_store_is_refused`,
/// `tests::an_unreadable_thread_store_is_refused`,
/// `tests::a_turn_not_from_the_engine_can_neither_propose_nor_grant`,
/// `tests::a_turn_off_the_owner_channel_can_neither_propose_nor_grant`,
/// `tests::a_typed_yes_from_the_window_grants`,
/// `crate::ask::tests::window_yes_tests::a_typed_yes_as_the_window_sends_it_grants`,
/// `tests::a_yes_carrying_another_window_key_grants_nothing`,
/// `crate::ask::tests::chat_owner_presence_tests::a_consumed_id_cannot_be_granted_again`,
/// `crate::ask::tests::chat_owner_presence_tests::a_chat_owner_yes_to_a_memory_change_grants_once_with_no_prompt`,
/// `crate::ask::tests::chat_owner_presence_tests::a_yes_during_the_prompt_is_refused_after_the_relock`,
/// `crate::ask::tests::chat_yes_tests::a_chat_yes_grants_each_kind_once_with_no_prompt`,
/// `crate::ask::tests::chat_yes_tests::only_a_typed_chat_yes_grants_each_kind_with_no_prompt`,
/// `crate::ask::tests::chat_yes_tests::an_unreadable_store_refuses_a_chat_yes_and_uses_nothing_up`.
pub fn permission(
    ctx: &ApprovalCtx,
    kind: &str,
    id: &str,
    payload: &Value,
) -> Result<Approved, Refused> {
    let id = id.to_string();
    if !ctx.turn.from_engine() {
        return Err(Refused::NotInTurn { id });
    }
    // #12453: a yes from the MCP surface, a non-owner console ask or an older client grants nothing.
    if !ctx.turn.owner_channel() {
        return Err(Refused::NotOwnerChannel { id });
    }
    let store = |reason| Refused::Store { reason };
    let mut log = open_store(&ctx.home).map_err(store)?;
    let entry = grantable(ctx, &log, kind, &id, payload)?;
    // #12975: by the stored kind (#13600), an owner chat grant needs the owner at this Mac.
    let chat_owner = ctx.turn.origin() == Some(AskOrigin::ChatOwner);
    // #14811: a chat yes skips Touch ID only on a turn marked typed.
    let grant = if needs_presence(chat_owner, ctx.turn.input(), &entry.kind) {
        // Never hold the store lock across a prompt that can last 120 s.
        drop(log);
        let sealed = presence::seal(ctx, &id, &entry)?;
        log = open_store(&ctx.home).map_err(store)?;
        let again = grantable(ctx, &log, kind, &id, payload)?;
        presence::confirm(ctx, &id, &again, &sealed)?;
        Grant::TouchId(Box::new(sealed))
    } else {
        // #13321: the owner's chat yes is enough; it seals no proof.
        Grant::without_presence(chat_owner)
    };
    let via = grant.via();
    let (proof, session) = grant.into_fields();
    let approved = Approved {
        id: id.clone(),
        kind: entry.kind.clone(),
        account: entry.account.clone(),
    };
    log.append(WriteRecord::Consumed {
        v: WRITE_APPROVAL_RECORD_VERSION,
        id,
        at: now(),
        proof,
        session,
    })
    .map_err(|e| store(e.to_string()))?;
    // #12453 control 5: audited once the grant is consumed.
    super::owner_audit::granted(ctx, &approved.kind, &approved.id, via);
    Ok(approved)
}

/// The proposal `id` from `log` when `ctx`'s turn may grant it now: every
/// check of [`permission`] but the presence step.
fn grantable(
    ctx: &ApprovalCtx,
    log: &LockedJsonl<WriteRecord>,
    kind: &str,
    id: &str,
    payload: &Value,
) -> Result<Entry, Refused> {
    let id = id.to_string();
    let entries = fold(log.records());
    let Some(entry) = entries.get(&id) else {
        return Err(Refused::Missing { id });
    };
    let refusal = if entry.voided {
        Some(Refused::Voided { id: id.clone() })
    } else if entry.consumed {
        Some(Refused::Consumed { id: id.clone() })
    } else if entry.instance != ctx.instance {
        Some(Refused::InstanceMismatch { id: id.clone() })
    } else if entry.thread_id != ctx.turn.thread_id() {
        Some(Refused::ThreadMismatch { id: id.clone() })
    } else if entry.account != ctx.account {
        Some(Refused::AccountMismatch { id: id.clone() })
    } else if entry.kind != kind {
        Some(Refused::KindMismatch { id: id.clone() })
    } else if entry.payload_sha256 != payload_hash(payload) {
        Some(Refused::PayloadMismatch { id: id.clone() })
    } else {
        None
    };
    if let Some(refused) = refusal {
        return Err(refused);
    }
    let turns = match owner_turns(&ctx.home, &ctx.instance, &ctx.turn) {
        Ok(turns) => turns,
        Err(reason) => return Err(Refused::ThreadStore { reason }),
    };
    let at_proposal = position(turns.get(..entry.owner_turns).unwrap_or(&[]));
    if turns.len() < entry.owner_turns || at_proposal.1 != entry.anchor_sha256 {
        return Err(Refused::ThreadChanged { id });
    }
    match turns.get(entry.owner_turns) {
        None => return Err(Refused::NotApproved { id }),
        // #14560: the window's notes after the typed words are not the owner's.
        Some(first) if !is_yes(answer_words(first), &id) => {
            return Err(Refused::Interrupted { id });
        }
        // See #12453: a yes grants only while it is the latest owner turn.
        Some(_) if turns.len() != entry.owner_turns + 1 => {
            return Err(Refused::Interrupted { id });
        }
        Some(_) => {}
    }
    Ok(entry.clone())
}

#[cfg(test)]
#[path = "tests/approval_tests.rs"]
mod tests;
