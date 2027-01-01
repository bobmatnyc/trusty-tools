//! A memory change the owner has read and said yes to (#13600).
//!
//! Why: a forget, a correction's `replaces` and an expiry each remove a true
//! fact for good, and text the owner never wrote can lead a model to ask for
//! one. The owner therefore reads the exact text first, and his yes is carried
//! out by the engine: a model that must repeat ids can repeat them wrongly, or
//! forget to.
//! The same holds for a save of text the owner did not type in his message
//! ([`source::typed_by_owner`]): it is held until he has read it.
//! What: [`hold`] answers such a save without writing. [`ask_owner`] records
//! one action of kind [`CHANGE_KIND`] for all of a turn, whose payload holds
//! each text to save, and each drawer's id and exact text to forget. On the
//! owner's yes [`AskEngine::answered_without_model`] reads each drawer again,
//! compares it with the payload, passes [`approval::permission`], saves the
//! texts shown, and then deletes the drawers shown and no other. It stops at
//! the first failure, and every failure leaves the rest as it is and says so.
//! Test: `super::tests::memory_change_tests`, `super::tests::memory_source_tests`.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use trusty_code::tools::ToolResult;
use uuid::Uuid;

use super::approval::{self, ApprovalCtx, ApprovalError};
use super::live_state::{ToolCallRecord, Turn};
use super::memory_forget::{
    FORGOTTEN, NOT_CONFIRMED, NOT_FORGOTTEN, NOTHING_FORGOTTEN, Removal, delete,
};
use super::memory_read::{OwnPalace, checked_palace_of, plain_error};
use super::memory_write::{
    FORGET_FAILED, FORGET_PARTWAY, MEMORY_FORGET_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME, socket,
    write_palace,
};
use super::owner_turns::{AskTurn, answer_words, in_turn, is_yes, owner_part};
use super::tools::memory_permissions::change_guard;
use super::{AskEngine, AskError, TurnLog};
use crate::assistants::AssistantHome;
use crate::settings::{self, SettingsError};
use crate::tools::assistant_memory::{REPLACES_PENDING, try_in_palace};

// #13600: the one test of what the owner typed (SLOC cap, and `mod.rs` is at it).
#[path = "memory_source.rs"]
pub(super) mod source;

/// The approval kind of a memory change.
pub(crate) const CHANGE_KIND: &str = "memory_change";
/// The most characters of one memory the owner is asked about.
pub(super) const MAX_CHARS: usize = 1000;
/// The most texts one question may ask to save.
pub(super) const MAX_SAVES: usize = 5;
/// The save argument naming the held save this call repeats in other words.
pub(super) const RETRY_OF: &str = "retry_of";
/// The result key holding a held save's number.
const HELD: &str = "held";
/// The status of a held save; the save-claim guard reads it as "not saved".
const HELD_STATUS: &str = "pending_approval";
/// Longest one read of a drawer may take.
const READ_BUDGET: Duration = Duration::from_secs(10);

/// The reply when a shown memory is not what it was.
pub(crate) const CHANGED: &str =
    "Not changed: that memory is different now, so nothing was forgotten. Ask me again.";
/// The reply to a yes whose question cannot be read back.
pub(crate) const UNREAD_APPROVAL: &str =
    "Not saved and nothing forgotten: I couldn't read what you approved.";
/// The reply to a yes the approval gate refused.
const NOT_USED: &str = "I couldn't use that yes, so nothing was forgotten. Ask me again.";
/// The reply to a yes whose change the manifest no longer grants (#12453).
pub(crate) const NOT_PERMITTED: &str =
    "I'm not allowed to change my memory now, so nothing was forgotten.";

/// The lead of the texts a yes stored.
pub(crate) const SAVED: &str = "Saved:";
/// The lead of the texts a yes did not store.
pub(crate) const NOT_STORED: &str = "Not saved:";
/// The lead of a text whose save may have run: its answer is an error or lost.
pub(crate) const UNCONFIRMED: &str = "I can't confirm that this was saved:";
/// The line after a failed save, whose question also named memories to forget.
pub(crate) const FORGET_SKIPPED: &str = "So nothing was forgotten.";

/// `line`, a reply that says nothing was forgotten, for a change that saves
/// (`saves`) and may also forget (`forgets`), so it names what did not happen.
/// Test: `tests::a_line_names_what_did_not_happen`.
pub(super) fn reworded(line: &str, saves: bool, forgets: bool) -> String {
    let what = match (saves, forgets) {
        (false, _) => return line.to_string(),
        (true, false) => "saved",
        (true, true) => "saved or forgotten",
    };
    line.replace("nothing was forgotten", &format!("nothing was {what}"))
        .replace(
            "I haven't forgotten anything",
            &format!("I haven't {what} anything"),
        )
}

/// `line`, from [`reworded`] for a change that saves, in a turn that stored
/// another fact at once: it says that the rest was not saved, never that
/// nothing was.
/// Test: `tests::a_line_beside_a_stored_fact_names_only_the_rest`,
/// `super::tests::memory_source_tests::a_fact_saved_beside_one_that_cannot_be_offered_is_not_denied`.
pub(super) fn beside_a_save(line: &str) -> String {
    line.replace(
        "nothing was saved or forgotten",
        "the rest was not saved and nothing was forgotten",
    )
    .replace("nothing was saved", "the rest was not saved")
    .replace(
        "I haven't saved or forgotten anything",
        "I haven't saved the rest or forgotten anything",
    )
    .replace("I haven't saved anything", "I haven't saved the rest")
}

/// One drawer of a change: its id, and its text as the owner read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Shown {
    pub(super) id: String,
    pub(super) text: String,
}

/// The stored payload: the exact texts to save, and the drawers to forget
/// once all of them are stored. A field this build does not know refuses the
/// whole change, so no part of one is carried out alone.
/// Test: `super::tests::memory_source_tests::an_unknown_payload_field_grants_nothing`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    save: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    forget: Vec<Shown>,
}

/// What reading one drawer by its id gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Kept {
    /// Its exact text.
    Text(String),
    /// The own palace holds no such drawer.
    Absent,
    /// Its text is over [`MAX_CHARS`], so the owner could not read it whole.
    TooLong,
    /// The memory service did not answer, or not usably.
    Unread,
}

/// `text` on one line, so no memory reads as two or as a line of the reply.
pub(super) fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `items` as one `- ` line each, every line after a line break, with hidden
/// characters as escapes.
fn bullets<'a>(items: impl Iterator<Item = &'a str>) -> String {
    let line = |t: &'a str| format!("\n- {}", approval::escaped(&one_line(t)));
    items.map(line).collect()
}

/// Answer a save of `text` that waits for the owner's yes. It writes nothing.
///
/// What: the result holds `text`, the earlier versions `args` names in
/// `replaces`, and `number`, which a repeated call names in [`RETRY_OF`]
/// (`retry` is the one this call names). It tells the model to repeat the
/// save in the owner's exact words if he typed it, and else to leave it.
/// Test: `super::tests::memory_source_tests::a_retry_in_the_owners_words_is_saved_and_asks_nothing`.
pub(super) fn hold(
    number: usize,
    args: &Value,
    text: &str,
    retry: Option<Value>,
    in_thread_file: bool,
) -> ToolResult {
    let replaces: Vec<&str> = args["replaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .collect();
    let then = if in_thread_file {
        "it is not saved in this conversation, and the owner is told so after your reply"
    } else {
        "after your reply the owner sees the exact text and is asked"
    };
    let note = format!(
        "Not saved yet. If the owner typed this himself in his current message, call \
         {MEMORY_REMEMBER_TOOL_NAME} again now with his exact words, as one unbroken part of that \
         message, with the same replaces, if any, and with {RETRY_OF} {number}. Otherwise do not \
         try again: {then}. Do not say that it is saved, and do not ask for a yes yourself."
    );
    let mut held = json!({
        "status": HELD_STATUS, "saved": false, "text": text, "note": note,
    });
    held[HELD] = json!(number);
    held[REPLACES_PENDING] = json!(replaces);
    if let Some(retry) = retry {
        held[RETRY_OF] = retry;
    }
    ToolResult::ok(held.to_string())
}

/// The result of a successful save call, else `None`.
fn save_record(call: &ToolCallRecord) -> Option<Value> {
    (call.ok && call.name == MEMORY_REMEMBER_TOOL_NAME)
        .then(|| serde_json::from_str(&call.text).ok())
        .flatten()
}

/// `calls` without each held save that a later successful save call names in
/// [`RETRY_OF`]: the later one, stored or held, stands for it.
/// Test: `super::tests::memory_source_tests::a_retry_in_the_owners_words_is_saved_and_asks_nothing`,
/// `super::tests::memory_source_tests::a_second_wording_is_the_only_one_asked_about`.
pub(super) fn standing(calls: &[ToolCallRecord]) -> Vec<ToolCallRecord> {
    let records: Vec<Option<Value>> = calls.iter().map(save_record).collect();
    let retried = |i: usize| {
        let held = records[i].as_ref().and_then(|r| r.get(HELD));
        held.is_some_and(|n| {
            let mut later = records[i + 1..].iter().flatten();
            later.any(|r| r.get(RETRY_OF) == Some(n))
        })
    };
    let kept = calls.iter().enumerate().filter(|(i, _)| !retried(*i));
    kept.map(|(_, call)| call.clone()).collect()
}

/// The distinct texts the saves among `calls` left waiting, first seen first.
pub(super) fn held_texts(calls: &[ToolCallRecord]) -> Vec<String> {
    let mut texts: Vec<String> = Vec::new();
    let held = calls.iter().filter_map(save_record);
    for record in held.filter(|r| r["status"] == HELD_STATUS) {
        if let Some(text) = record["text"].as_str().map(str::to_string)
            && !texts.contains(&text)
        {
            texts.push(text);
        }
    }
    texts
}

/// The palace `home`'s changes use: the one the write tools use, with the id
/// it reached.
pub(super) fn own_palace(home: &AssistantHome) -> Result<OwnPalace, String> {
    write_palace(home, checked_palace_of(home))
}

/// Drawer `id` of `own`, read by its id, so a fact no list page holds is read
/// too. The reason of a failed read is logged only.
/// Test: `super::tests::memory_change_tests::a_fact_no_list_shows_can_be_shown_and_forgotten`.
async fn read(assistant: &str, own: &OwnPalace, id: &str) -> Kept {
    let Ok(uuid) = Uuid::parse_str(id) else {
        return Kept::Absent;
    };
    let got = settings::memory::get_at(&socket(), assistant, &own.reached, uuid, READ_BUDGET).await;
    match got {
        Ok(drawer) => match drawer["drawer"]["content"].as_str() {
            Some(text) if text.chars().count() > MAX_CHARS => Kept::TooLong,
            Some(text) => Kept::Text(text.to_string()),
            None => Kept::Unread,
        },
        Err(SettingsError::NotFound(_) | SettingsError::PalaceMissing(_)) => Kept::Absent,
        Err(e) => {
            tracing::warn!(detail = %e, "ask: memory forget labels unread");
            Kept::Unread
        }
    }
}

/// [`read`] of each of `ids`, in order; after a failed one the rest is not
/// tried, so an unreachable service costs one wait.
pub(super) async fn read_all(assistant: &str, own: &OwnPalace, ids: &[String]) -> Vec<Kept> {
    let mut kept: Vec<Kept> = Vec::with_capacity(ids.len());
    for id in ids {
        let next = match kept.last() {
            Some(Kept::Unread) => Kept::Unread,
            _ => read(assistant, own, id).await,
        };
        kept.push(next);
    }
    kept
}

/// Record the one question "save these, forget those?" for `turn`'s owner.
///
/// Why: this is the ONE place that decides that a forget asks first, whoever
/// asked for it. Whether the owner's own "forget X" may skip the question is
/// his open decision; until then every forget that can be asked about comes
/// through here. In a thread file none can, and none is carried out.
/// What: one action of [`CHANGE_KIND`] that binds each exact text of `save`,
/// and each id and exact text of `forget`; the owner reads `display`. Changes
/// nothing. An action of another kind waiting in this turn is kept, and this
/// one is refused.
/// Test: `super::tests::memory_change_tests::a_forget_a_mail_led_to_deletes_nothing_and_shows_the_text`,
/// `super::tests::memory_change_tests::a_mail_waiting_in_the_same_turn_is_not_cancelled`.
pub(super) async fn ask_owner(
    home: &AssistantHome,
    turn: &AskTurn,
    own: &OwnPalace,
    save: Vec<String>,
    mut forget: Vec<Shown>,
    display: Value,
) -> Result<(), ApprovalError> {
    forget.sort_by(|a, b| a.id.cmp(&b.id));
    let change = Change { save, forget };
    let payload = json!(change);
    let ctx = ctx(home, turn, own);
    tokio::task::spawn_blocking(move || {
        approval::propose_shown(&ctx, CHANGE_KIND, &payload, Some(&display)).map(|_| ())
    })
    .await
    .unwrap_or_else(|e| {
        Err(ApprovalError::Store {
            reason: e.to_string(),
        })
    })
}

/// The approval context of a change in `own`.
fn ctx(home: &AssistantHome, turn: &AskTurn, own: &OwnPalace) -> ApprovalCtx {
    ApprovalCtx {
        home: home.path().to_path_buf(),
        instance: home.id().as_str().to_string(),
        turn: turn.clone(),
        account: own.name.clone(),
    }
}

/// `Ok` when drawer `row.id` still holds exactly `row.text`; else the reply
/// line that says why nothing is deleted.
async fn unchanged(assistant: &str, own: &OwnPalace, row: &Shown) -> Result<(), &'static str> {
    match read(assistant, own, &row.id).await {
        Kept::Text(text) if text == row.text => Ok(()),
        Kept::Unread => Err(NOTHING_FORGOTTEN),
        Kept::Text(_) | Kept::TooLong | Kept::Absent => Err(CHANGED),
    }
}

/// Whether `question` is short enough to be a yes, so the approval store is
/// not opened for any other message; [`approval::answered_by`] decides.
/// #14811: [`super::spoken`] reads it to find a spoken yes.
pub(super) fn may_be_yes(question: &str) -> bool {
    let mut words = answer_words(owner_part(question)).split_whitespace();
    let yes = words
        .next()
        .is_some_and(|w| w.trim_end_matches(['.', '!']).eq_ignore_ascii_case("yes"));
    yes && words.count() <= 1
}

impl AskEngine {
    /// The reply to an owner's message the engine answers itself: a typed
    /// decline (#13350), or #13600 a yes to a memory change; `None` for any
    /// other message, which then runs a normal turn.
    ///
    /// What: a yes counts on an owner channel in a plain ask only; a thread
    /// file holds one turn, so no yes can follow a question in one. The turn
    /// is logged with its reply, so later turns know the outcome. A bare yes
    /// whose question cannot be read back changes nothing, says so and is not
    /// logged.
    /// Test: `super::tests::memory_change_tests::the_yes_deletes_exactly_the_shown_row_and_runs_no_model`,
    /// `super::tests::memory_change_tests::a_spoken_yes_to_a_memory_change_forgets_nothing`,
    /// `super::tests::memory_change_tests::an_unreadable_store_forgets_nothing_and_says_so`,
    /// `super::tests::decline_reply_tests::an_owner_decline_reply_declines_and_runs_no_model`.
    pub(super) async fn answered_without_model(
        &self,
        question: &str,
        asked_at: &str,
    ) -> Option<Result<String, AskError>> {
        // #14811: a spoken yes is answered first, and grants nothing.
        if let Some(reply) = self.spoken_yes(question, asked_at).await {
            return Some(reply);
        }
        let declined = crate::handoff::decline_reply(&self.home, self.origin, question).await;
        if declined.is_some() {
            return declined;
        }
        let key = self.thread_key.as_deref();
        // #14811: only a typed mark grants a chat yes with no prompt.
        let turn = self.turn_of(None, key, question);
        if self.thread.is_some() || !turn.owner_channel() || !may_be_yes(question) {
            return None;
        }
        let home = self.home.path().to_path_buf();
        let instance = self.home.id().as_str().to_string();
        let asking = turn.clone();
        let found = tokio::task::spawn_blocking(move || {
            approval::answered_by(&home, &instance, &asking, CHANGE_KIND)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
        let (id, payload) = match found {
            Ok(None) => return None,
            Ok(Some(open)) => open,
            Err(e) => {
                tracing::warn!(error = %e, "ask: the action a yes answers could not be read");
                let bare = is_yes(answer_words(owner_part(question)), "");
                return bare.then(|| Ok(UNREAD_APPROVAL.to_string()));
            }
        };
        // In the turn, as every tool call of a model's turn runs.
        let work = carry_out(&self.home, &turn, &id, payload);
        let reply = in_turn(turn.clone(), work).await;
        let log = TurnLog::for_home(&self.home);
        let asked_at = asked_at.to_string();
        let ran = Turn::default();
        let logged = self.log_plain_turn(&log, question, &reply, asked_at, &ran, false, Vec::new());
        if let Err(e) = logged.await {
            // The change is done or refused already; the owner must read which.
            tracing::error!(error = %e, "ask: the turn of a memory change was not logged");
        }
        Some(Ok(reply))
    }
}

/// Carry out action `id` with `payload` on the owner's yes in `turn`; the
/// reply, which says what was saved and forgotten and what was not.
///
/// What: every drawer is read again and must hold the shown text, and the
/// memory service must answer, before [`approval::permission`] uses up the
/// yes; a typed yes is enough on every owner channel. #12453: so must the
/// manifest's grants ([`change_guard`]); a refusal leaves the yes unused,
/// since no change ran, and every later yes is checked again. Then [`run`]
/// changes the memory under that one mutation guard.
/// Test: `super::tests::memory_change_tests::a_fact_changed_since_the_question_is_kept`,
/// `super::tests::memory_permissions_tests::a_forget_whose_grant_is_revoked_before_the_yes_deletes_nothing`,
/// `super::tests::memory_change_tests::a_typed_console_yes_is_enough_and_works_once`.
async fn carry_out(home: &AssistantHome, turn: &AskTurn, id: &str, payload: Value) -> String {
    let assistant = home.id().as_str();
    let change = match serde_json::from_value::<Change>(payload.clone()) {
        Ok(change) if !(change.save.is_empty() && change.forget.is_empty()) => change,
        _ => {
            tracing::warn!(id, "ask: the payload of a memory change is not usable");
            return UNREAD_APPROVAL.into();
        }
    };
    let (saves, forgets) = (!change.save.is_empty(), !change.forget.is_empty());
    let own = match own_palace(home) {
        Ok(own) => own,
        Err(e) => {
            tracing::warn!(error = %e, "ask: memory forget palace unavailable");
            return reworded(NOTHING_FORGOTTEN, saves, forgets);
        }
    };
    for row in &change.forget {
        if let Err(line) = unchanged(assistant, &own, row).await {
            return reworded(line, saves, forgets);
        }
    }
    // Before the yes is used up: a service that is down stored nothing.
    if saves && let Err(e) = answers().await {
        tracing::warn!(error = %e, "ask: the memory service did not answer before a save");
        return reworded(NOTHING_FORGOTTEN, saves, forgets);
    }
    // #12453: the grants, before the yes is used up; the guard is held across
    // `run`. The reason is logged; it names no memory text.
    let _guard = match change_guard(home, saves, forgets).await {
        Ok(guard) => guard,
        Err(refused) => {
            let tool = match forgets {
                true => MEMORY_FORGET_TOOL_NAME,
                false => MEMORY_REMEMBER_TOOL_NAME,
            };
            let _ = plain_error(tool, NOT_PERMITTED, &refused);
            return reworded(NOT_PERMITTED, saves, forgets);
        }
    };
    let (ctx, action) = (ctx(home, turn, &own), id.to_string());
    let granted = tokio::task::spawn_blocking(move || {
        approval::permission(&ctx, CHANGE_KIND, &action, &payload)
    })
    .await;
    let why = match granted {
        Ok(Ok(_)) => return run(assistant, &own, &change).await,
        Ok(Err(e)) => e.to_string(),
        Err(e) => e.to_string(),
    };
    tracing::warn!(error = %why, "ask: a yes to a memory change was refused");
    reworded(NOT_USED, saves, forgets)
}

/// `Ok` when the memory service answers a read.
async fn answers() -> anyhow::Result<()> {
    use crate::memory::checked_rpc::call_with_timeout;
    call_with_timeout(&socket(), "palace_list", json!({}), READ_BUDGET).await?;
    Ok(())
}

/// Save each text of `change` as it was shown, then forget its drawers; the
/// reply says what happened to each.
///
/// What: the first text not stored ends the run: no later text is sent, and
/// nothing is forgotten, so a correction never loses the old fact for a new
/// one that is not there. A call the daemon answered with an error, or not at
/// all, may have been stored, so it is [`UNCONFIRMED`]. #13892: each call goes
/// to the id `own` reached when [`carry_out`] checked it.
/// Test: `super::tests::memory_source_tests::the_yes_stores_exactly_the_shown_bytes_once_and_runs_no_model`,
/// `super::tests::memory_source_tests::a_failed_save_stops_the_change_and_keeps_the_old_fact`.
async fn run(assistant: &str, own: &OwnPalace, change: &Change) -> String {
    let list = |lead: &str, texts: &[String]| {
        let lines = bullets(texts.iter().map(String::as_str));
        format!("{lead}{lines}")
    };
    for (n, text) in change.save.iter().enumerate() {
        let args = json!({ "text": text });
        let tool = MEMORY_REMEMBER_TOOL_NAME;
        let (lead, why) = match try_in_palace(&socket(), assistant, own, tool, args).await {
            Ok(trusty_agents_common::ToolResult::Success(_)) => continue,
            Ok(trusty_agents_common::ToolResult::Error { message, .. }) => (UNCONFIRMED, message),
            Err(refused) => (NOT_STORED, refused),
        };
        // Logged as every failed memory call is; the owner reads `lead`.
        let _ = plain_error(tool, lead, &why);
        let (done, rest) = change.save.split_at(n);
        let mut out = Vec::new();
        if !done.is_empty() {
            out.push(list(SAVED, done));
        }
        out.push(list(lead, &rest[..1]));
        if rest.len() > 1 {
            out.push(list(NOT_STORED, &rest[1..]));
        }
        if !change.forget.is_empty() {
            out.push(FORGET_SKIPPED.to_string());
        }
        return out.join("\n");
    }
    let mut out = Vec::new();
    if !change.save.is_empty() {
        out.push(list(SAVED, &change.save));
    }
    if !change.forget.is_empty() {
        out.push(forget(assistant, own, &change.forget).await);
    }
    out.join("\n\n")
}

/// Delete `rows`, in order, and say what happened.
///
/// What: each row is read once more just before its delete, because it can
/// change after the yes. Stops at the first row that changed, that was not
/// deleted, or whose removal has no audit record (#13235: the next one would
/// have none either).
/// The ids and raw reasons are logged only (#13439).
/// Test: `super::tests::memory_forget_tests::an_approved_forget_that_stops_partway_says_some_was_forgotten`,
/// `super::tests::memory_forget_tests::an_approved_forget_stops_at_a_removal_that_could_not_be_audited`,
/// `super::tests::memory_forget_tests::a_failed_delete_logs_no_removal`.
async fn forget(assistant: &str, own: &OwnPalace, rows: &[Shown]) -> String {
    for (n, row) in rows.iter().enumerate() {
        let (line, removed, why) = match unchanged(assistant, own, row).await {
            Err(line) => (line, false, "it could not be read as shown".to_string()),
            Ok(()) => match delete(assistant, own, &row.id).await {
                Ok(Removal::Audited) => continue,
                Ok(Removal::Unaudited(e)) => (NOT_CONFIRMED, true, e),
                // The answer may have been lost, so say "still there" only when it is.
                Err(e) => match unchanged(assistant, own, row).await {
                    Ok(()) => (NOT_FORGOTTEN, false, e),
                    Err(_) => (FORGET_FAILED, false, e),
                },
            },
        };
        let (done, rest) = rows.split_at(n);
        let ids = |rows: &[Shown]| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        let detail = format!(
            "Drawer {}: {why}. Deleted before it: {:?}. Not attempted: {:?}",
            row.id,
            ids(done),
            ids(&rest[1..])
        );
        // Logged as every failed memory call is; the owner reads `line`.
        let _ = plain_error(MEMORY_FORGET_TOOL_NAME, line, &detail);
        if rows.len() == 1 || (done.is_empty() && !removed) {
            return line.into();
        }
        let mut out = FORGET_PARTWAY.to_string();
        if !done.is_empty() {
            out.push_str("\nForgotten:");
            out.push_str(&bullets(done.iter().map(|r| r.text.as_str())));
        }
        out.push_str("\nNot confirmed:");
        out.push_str(&bullets(rest.iter().map(|r| r.text.as_str())));
        return out;
    }
    let all = bullets(rows.iter().map(|r| r.text.as_str()));
    format!("{FORGOTTEN}{all}")
}

#[cfg(test)]
mod tests {
    use super::super::memory_forget::{ANOTHER_WAITS, NOT_ASKED, SAVES_TOO_BIG};
    use super::*;

    /// Every reply line shared by saves and forgets names what did not happen.
    #[test]
    fn a_line_names_what_did_not_happen() {
        for line in [
            NOTHING_FORGOTTEN,
            CHANGED,
            NOT_USED,
            ANOTHER_WAITS,
            NOT_ASKED,
        ] {
            assert_eq!(reworded(line, false, true), line);
            let save = reworded(line, true, false);
            assert!(
                save.contains("saved") && !save.contains("forgotten"),
                "{save}"
            );
            let both = reworded(line, true, true);
            assert!(both.contains("saved or forgotten"), "{both}");
        }
    }

    /// #13600: beside a stored fact, each line a turn's end can give names the
    /// rest, and denies no save that ran.
    #[test]
    fn a_line_beside_a_stored_fact_names_only_the_rest() {
        for line in [NOTHING_FORGOTTEN, SAVES_TOO_BIG, ANOTHER_WAITS, NOT_ASKED] {
            for forgets in [false, true] {
                let said = beside_a_save(&reworded(line, true, forgets));
                assert!(said.contains("the rest"), "{said}");
                assert!(!said.contains("nothing was saved"), "{said}");
                assert!(!said.contains("haven't saved anything"), "{said}");
                assert!(!said.contains("saved or forgotten"), "{said}");
                assert_eq!(said.contains("forgotten"), forgets, "{said}");
            }
        }
    }
}
