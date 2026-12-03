//! Rebuild a managed session from trusty-memory (#12518, S2a, S2b).
//!
//! Why: adopting a managed id after a restart must find the session's
//! durable record, or prove there is none, before the call proceeds. Minting
//! an empty session under the real id while memory is down would let its
//! first slot write retire the real record (design section 3).
//! What: `DurableStore::lookup` answers a tri-state: `Ok(Found)`,
//! `Ok(NotFound)` (memory answered and holds no live `/record`), or
//! `Err` (unavailable: fail closed). [`DurableStore::durable_session_ids`]
//! lists every live record id for the workstream boot pass. (S2b) A found
//! session also carries its goals, todos, approvals and budget slots.
//! `restored_transcript` rebuilds a PM transcript from text turns.
//! Test: `task::protocol::durable_tests::*`, `session::durable_tests::*`.

use std::collections::HashSet;

use chrono::Utc;
use serde_json::{Value, json};
use trusty_common::memory_rpc::MemoryRpcError;

use crate::agent_loop::Transcript;
use crate::binding::ProjectBinding;
use crate::memory_envelope::call_tool_wrapped;
use crate::session::durable::{
    DurableError, DurableStore, DurableTarget, HistoryPair, RestoredSlots, SlotAspect, aspect_tag,
    session_tag, slot_key, slot_tag,
};
use crate::session::memory_sink::{PalaceCreation, derive_palace_id_for_project};
use crate::session::model::Session;

/// The `/record` slot's schema version.
pub(crate) const RECORD_VERSION: u64 = 1;

/// Upper bound on drawers read per restore listing. Displaced slot drawers
/// keep the session tag, so the listing grows with every write. The listing
/// is newest first and the live record is rewritten at every run start and
/// end, so it sits among the newest rows; only a listing with NO live record
/// that reaches this bound fails closed.
const RESTORE_LIST_LIMIT: u64 = 2000;

/// The S2b state slots a restore decodes; each is read on its own when the
/// session listing is incomplete (#12518).
const STATE_ASPECTS: [SlotAspect; 4] = [
    SlotAspect::Goals,
    SlotAspect::Todos,
    SlotAspect::Approvals,
    SlotAspect::Budget,
];

/// Upper bound on records read by the boot pass; reaching it is incomplete.
/// A listing past the memory client's 32 MiB frame is a transport error, so
/// it is not an answer either: the boot pass prunes nothing (#12518 S2b,
/// deferred finding 6).
const BOOT_LIST_LIMIT: u64 = 20_000;

/// A session rebuilt from its slots.
#[derive(Debug)]
pub(crate) struct Restored {
    pub session: Session,
    pub runs_completed: u64,
    pub history: Vec<HistoryPair>,
    /// Fewer text turns came back than runs completed.
    pub partial: bool,
    /// How many live slots were read.
    pub slots: usize,
    pub target: DurableTarget,
    /// #12518 (S2b): goals, todos, approvals and budget.
    pub state: RestoredSlots,
}

/// What a lookup found when memory answered.
#[derive(Debug)]
pub(crate) enum Lookup {
    /// A live record; rebuild from it.
    Found(Box<Restored>),
    /// No live record. `Some` names where a newly minted session writes;
    /// `None` means the binding has no durability (projectless, no palace
    /// identity, or a temp root whose palace does not exist).
    NotFound(Option<DurableTarget>),
}

/// The palace a binding's session state lives in, or `None` when it has no
/// durability. Same derivation and #4638 create rule as the turn recorder.
pub(crate) fn target_for(binding: &ProjectBinding) -> Option<DurableTarget> {
    let root = binding.root()?;
    let palace = derive_palace_id_for_project(root).ok()?;
    let creation = if trusty_common::bin_resolve::is_under_system_temp(root) {
        PalaceCreation::Forbidden
    } else {
        PalaceCreation::Allowed
    };
    Some(DurableTarget {
        palace,
        creation,
        ready: false,
    })
}

/// Whether the daemon answered with an error (as opposed to not answering).
fn daemon_answered(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|cause| cause.downcast_ref::<MemoryRpcError>().is_some())
}

/// Whether the daemon answered its genuine-absence code (`-32004`, which
/// trusty-memory's `JsonRpcResponse::from_anyhow` gives only to a
/// `PalaceRegistry::open_error_is_absent` error). #12518: any other answered
/// error (open-queue timeout, redb, I/O) is not "missing".
fn daemon_said_not_found(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause
            .downcast_ref::<MemoryRpcError>()
            .is_some_and(MemoryRpcError::is_not_found)
    })
}

fn unavailable(e: &anyhow::Error) -> DurableError {
    DurableError::Unavailable(e.to_string())
}

/// Live `(fact_key, content)` slot rows of a `memory_list` reply: rows that
/// still hold their slot (a displaced row lists `fact_key: null`) and whose
/// `expires_at` has not passed (prune on read). Says nothing about whether
/// the reply is complete; see `require_complete`.
fn live_slots(reply: &Value) -> Result<Vec<(String, String)>, DurableError> {
    let now = Utc::now();
    Ok(listed_drawers(reply)?
        .iter()
        .filter(|d| {
            d.get("expires_at")
                .and_then(Value::as_str)
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .is_none_or(|t| t > now)
        })
        .filter_map(|d| {
            let key = d.get("fact_key")?.as_str()?.to_string();
            let content = d.get("content")?.as_str()?.to_string();
            Some((key, content))
        })
        .collect())
}

fn listed_drawers(reply: &Value) -> Result<&Vec<Value>, DurableError> {
    reply
        .get("drawers")
        .and_then(Value::as_array)
        .ok_or_else(|| DurableError::Unavailable("memory_list: no drawers array".to_string()))
}

/// #12518: a reply the daemon's byte cap folded (`truncated: true`) or one
/// that filled `limit` may omit live rows, so an answer that depends on a row
/// being ABSENT must not trust it: `Unavailable`.
fn require_complete(reply: &Value, limit: u64) -> Result<(), DurableError> {
    if reply.get("truncated").and_then(Value::as_bool) == Some(true) {
        return Err(DurableError::Unavailable(
            "memory_list: the listing was truncated".to_string(),
        ));
    }
    if listed_drawers(reply)?.len() as u64 >= limit {
        return Err(DurableError::Unavailable(format!(
            "memory_list: the listing reached its {limit}-drawer limit"
        )));
    }
    Ok(())
}

/// Pair a chat history's alternating user/assistant messages.
fn history_pairs(reply: &Value) -> Vec<HistoryPair> {
    let messages = reply
        .get("history")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let text = |m: &Value, role: &str| {
        (m.get("role").and_then(Value::as_str) == Some(role))
            .then(|| m.get("content").and_then(Value::as_str).map(str::to_string))
            .flatten()
    };
    messages
        .windows(2)
        .filter_map(|w| Some((text(&w[0], "user")?, text(&w[1], "assistant")?)))
        .collect()
}

impl DurableStore {
    /// Does `palace` exist? `Err` when the daemon did not answer.
    /// Session `id`'s live `aspect` row, read through its own slot tag.
    ///
    /// Why (#12518, S2b): a slot missing from an incomplete session listing is
    /// unknown, not empty; decoding it as empty lets the next write retire it.
    /// What: lists by `slot_tag`; the slot's live holder is `Some`. `None`
    /// only when this listing is complete; an incomplete one or any transport
    /// failure is `Unavailable` (fail closed).
    /// Test: `session::durable_s2b_tests::a_goals_slot_past_an_incomplete_listing_is_never_overwritten`.
    async fn read_slot(
        &self,
        palace: &str,
        id: &str,
        aspect: SlotAspect,
    ) -> Result<Option<(String, String)>, DurableError> {
        let args = json!({
            "palace": palace,
            "tag": slot_tag(id, aspect),
            "limit": RESTORE_LIST_LIMIT,
            "full": true,
        });
        let reply = call_tool_wrapped(self.socket(), "memory_list", args)
            .await
            .map_err(|e| unavailable(&e))?;
        let key = slot_key(id, aspect);
        if let Some(row) = live_slots(&reply)?.into_iter().find(|(k, _)| *k == key) {
            return Ok(Some(row));
        }
        require_complete(&reply, RESTORE_LIST_LIMIT)?;
        Ok(None)
    }

    async fn palace_exists(&self, palace: &str) -> Result<bool, DurableError> {
        match call_tool_wrapped(self.socket(), "palace_info", json!({"palace": palace})).await {
            Ok(_) => Ok(true),
            Err(e) if daemon_said_not_found(&e) => Ok(false),
            Err(e) => Err(unavailable(&e)),
        }
    }

    /// Find managed session `id`'s durable record for a call bound to
    /// `binding`.
    ///
    /// Why: the adopt arm of `task.run` and `session.create` must not mint
    /// under an id whose state it could not check.
    /// What: resolves the palace (`target_for`); probes it; lists the
    /// session's slots by tag; decodes `/record`; reads the chat history when
    /// a run completed. When that listing is incomplete, each S2b slot it did
    /// not return is read through its own tag (`read_slot`). A missing palace
    /// or record is `NotFound`; a chat read the daemon refused is a partial
    /// restore; any transport failure, an unreadable or incomplete listing
    /// that leaves a slot unknown, or a corrupt record is `Err`.
    /// Test: `task::protocol::durable_tests::task_run_restores_a_managed_session_after_a_registry_restart`,
    /// `task::protocol::durable_tests::task_run_fails_closed_when_memory_is_down_on_adopt`,
    /// `session::durable_s2b_tests::a_goals_slot_past_an_incomplete_listing_is_never_overwritten`.
    pub(crate) async fn lookup(
        &self,
        id: &str,
        binding: &ProjectBinding,
    ) -> Result<Lookup, DurableError> {
        let Some(mut target) = target_for(binding) else {
            return Ok(Lookup::NotFound(None));
        };
        if !self.palace_exists(&target.palace).await? {
            // #4638: a temp root never creates a palace, so it has no
            // durability; a durable root's palace is created on first write.
            return Ok(Lookup::NotFound(
                (target.creation == PalaceCreation::Allowed).then_some(target),
            ));
        }
        target.ready = true;
        let args = json!({
            "palace": target.palace,
            "tag": session_tag(id),
            "limit": RESTORE_LIST_LIMIT,
            // #12518: past the 48 KiB byte cap; incompleteness fails closed.
            "full": true,
        });
        let reply = call_tool_wrapped(self.socket(), "memory_list", args)
            .await
            .map_err(|e| unavailable(&e))?;
        let mut slots = live_slots(&reply)?;
        let record_key = slot_key(id, SlotAspect::Record);
        // #12518: one drawer at most holds a fact_key, so a listed holder is
        // authoritative even in a truncated or limit-filled listing; only
        // "no record" needs the listing to be complete.
        let Some((_, record)) = slots.iter().find(|(k, _)| *k == record_key) else {
            require_complete(&reply, RESTORE_LIST_LIMIT)?;
            return Ok(Lookup::NotFound(Some(target)));
        };
        let corrupt = |reason: String| DurableError::Corrupt {
            id: id.to_string(),
            reason,
        };
        let record: Value = serde_json::from_str(record).map_err(|e| corrupt(e.to_string()))?;
        let session: Session = serde_json::from_value(record["session"].clone())
            .map_err(|e| corrupt(e.to_string()))?;
        if session.id != id {
            return Err(corrupt(format!("record names session `{}`", session.id)));
        }
        let runs_completed = record["runs_completed"].as_u64().unwrap_or(0);
        let history = if runs_completed == 0 {
            Vec::new()
        } else {
            let args = json!({"palace": target.palace, "session_id": id});
            match call_tool_wrapped(self.socket(), "chat_session_get", args).await {
                Ok(reply) => history_pairs(&reply),
                Err(e) if daemon_answered(&e) => Vec::new(),
                Err(e) => return Err(unavailable(&e)),
            }
        };
        // #12518 (S2b): a state slot an incomplete listing did not return is
        // unknown, never empty: read it on its own, or fail closed.
        if require_complete(&reply, RESTORE_LIST_LIMIT).is_err() {
            for aspect in STATE_ASPECTS {
                let key = slot_key(id, aspect);
                if !slots.iter().any(|(k, _)| *k == key)
                    && let Some(row) = self.read_slot(&target.palace, id, aspect).await?
                {
                    slots.push(row);
                }
            }
        }
        // #12518 (S2b): an undecodable state slot is skipped, never fatal.
        let state = RestoredSlots::decode(id, &slots);
        let partial = (history.len() as u64) < runs_completed || state.undecodable;
        Ok(Lookup::Found(Box::new(Restored {
            session,
            runs_completed,
            history,
            partial,
            slots: slots.len(),
            target,
            state,
        })))
    }

    /// Every session id with a live `/record` slot in `binding`'s palace.
    ///
    /// Why: the workstream boot pass keeps these ids (#12518, design section 1).
    /// What: empty for a binding with no durability or no palace; `Err` when
    /// the daemon did not answer.
    /// Test: `workstreams::store::store_tests::reconcile_keeps_durable_session_ids`.
    pub async fn durable_session_ids(
        &self,
        binding: &ProjectBinding,
    ) -> Result<HashSet<String>, DurableError> {
        let Some(target) = target_for(binding) else {
            return Ok(HashSet::new());
        };
        if !self.palace_exists(&target.palace).await? {
            return Ok(HashSet::new());
        }
        let args = json!({
            "palace": target.palace,
            "tag": aspect_tag(SlotAspect::Record),
            "limit": BOOT_LIST_LIMIT,
            "full": true,
        });
        let reply = call_tool_wrapped(self.socket(), "memory_list", args)
            .await
            .map_err(|e| unavailable(&e))?;
        let suffix = format!("/{}", SlotAspect::Record.as_str());
        require_complete(&reply, BOOT_LIST_LIMIT)?;
        Ok(live_slots(&reply)?
            .into_iter()
            .filter_map(|(key, _)| {
                key.strip_prefix("tc-session:")?
                    .strip_suffix(&suffix)
                    .map(str::to_string)
            })
            .collect())
    }
}

/// A PM transcript rebuilt from text turns, ending with the new `task`.
///
/// Why: the restored conversation must alternate user/assistant with no
/// dangling tool call, which a text-only history guarantees (design section 2).
/// What: `system`, then each (prompt, reply) pair, then `task`; with no
/// history this is `Transcript::seed(system, task)`.
/// Test: `task::protocol::durable_tests::task_run_restores_a_managed_session_after_a_registry_restart`.
pub(crate) fn restored_transcript(system: &str, history: &[HistoryPair], task: &str) -> Transcript {
    let Some(((first_prompt, first_reply), rest)) = history.split_first() else {
        return Transcript::seed(system, task);
    };
    let mut transcript = Transcript::seed(system, first_prompt);
    transcript.push_assistant(Some(first_reply.clone()), &[]);
    for (prompt, reply) in rest {
        transcript.push_user(prompt);
        transcript.push_assistant(Some(reply.clone()), &[]);
    }
    transcript.push_user(task);
    transcript
}
