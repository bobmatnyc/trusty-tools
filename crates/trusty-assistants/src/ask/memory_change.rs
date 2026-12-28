//! A memory change the owner has read and said yes to (#13600).
//!
//! Why: a forget, a correction's `replaces` and an expiry each remove a true
//! fact for good, and text the owner never wrote can lead a model to ask for
//! one. The owner therefore reads the exact text first, and his yes is carried
//! out by the engine: a model that must repeat ids can repeat them wrongly, or
//! forget to.
//! What: [`ask_owner`] records one action of kind [`CHANGE_KIND`] whose
//! payload holds each drawer's id and exact text. On the owner's yes
//! [`AskEngine::answered_without_model`] reads each drawer again, compares it
//! with the payload, passes [`approval::permission`], and then deletes the
//! drawers shown and no other. It stops at the first failure, and every
//! failure leaves the rest in place and says so.
//! Test: `super::tests::memory_change_tests` — the whole module.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::approval::{self, ApprovalCtx, ApprovalError, Refused};
use super::live_state::Turn;
use super::memory_forget::{
    FORGOTTEN, NOT_CONFIRMED, NOT_FORGOTTEN, NOTHING_FORGOTTEN, Removal, delete,
};
use super::memory_read::{OwnPalace, checked_palace_of, plain_error};
use super::memory_write::{
    FORGET_FAILED, FORGET_PARTWAY, MEMORY_FORGET_TOOL_NAME, socket, write_palace,
};
use super::owner_turns::{AskTurn, answer_words, in_turn, is_yes, owner_part};
use super::{AskEngine, AskError, TurnLog, turn_for};
use crate::assistants::AssistantHome;
use crate::settings::{self, SettingsError};

/// The approval kind of a memory change.
pub(crate) const CHANGE_KIND: &str = "memory_change";
/// The most characters of one memory the owner is asked about.
const MAX_CHARS: usize = 1000;
/// Longest one read of a drawer may take.
const READ_BUDGET: Duration = Duration::from_secs(10);

/// The reply when a shown memory is not what it was.
pub(crate) const CHANGED: &str =
    "Not changed: that memory is different now, so nothing was forgotten. Ask me again.";
/// The reply to a yes whose question cannot be read back.
pub(crate) const UNREAD_APPROVAL: &str =
    "Not saved and nothing forgotten: I couldn't read what you approved.";
/// The reply to a console yes the owner did not confirm at the Mac.
pub(crate) const NO_PRESENCE: &str = "Not changed: this yes also has to be confirmed at the Mac, \
     and it was not, so nothing was forgotten. Ask me again.";
/// The reply to a yes the approval gate refused for any other reason.
const NOT_USED: &str = "I couldn't use that yes, so nothing was forgotten. Ask me again.";

/// One drawer of a change: its id, and its text as the owner read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Shown {
    pub(super) id: String,
    pub(super) text: String,
}

/// The stored payload. A field this build does not know refuses the whole
/// change, so no part of one is carried out alone.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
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

/// `items` as one `- ` line each, every line after a line break.
fn bullets<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items.map(|t| format!("\n- {}", one_line(t))).collect()
}

/// The palace `home`'s changes use: the one the write tools use, with the id
/// it reached.
pub(super) fn own_palace(home: &AssistantHome) -> Result<OwnPalace, String> {
    let own = checked_palace_of(home)?;
    let name = write_palace(home, Ok(own.name))?;
    Ok(OwnPalace {
        name,
        reached: own.reached,
    })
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

/// Record the question "forget these?" for `turn`'s owner.
///
/// Why: this is the ONE place that decides that a forget asks first, whoever
/// asked for it. Whether the owner's own "forget X" may skip the question is
/// his open decision; until then every forget that can be asked about comes
/// through here. In a thread file none can, and none is carried out.
/// What: one action of [`CHANGE_KIND`] that binds each id and exact text of
/// `forget`; the owner reads `display`. Deletes nothing. An action of another
/// kind waiting in this turn is kept, and this one is refused.
/// Test: `super::tests::memory_change_tests::a_forget_a_mail_led_to_deletes_nothing_and_shows_the_text`,
/// `super::tests::memory_change_tests::a_mail_waiting_in_the_same_turn_is_not_cancelled`.
pub(super) async fn ask_owner(
    home: &AssistantHome,
    turn: &AskTurn,
    own: &OwnPalace,
    mut forget: Vec<Shown>,
    display: Value,
) -> Result<(), ApprovalError> {
    forget.sort_by(|a, b| a.id.cmp(&b.id));
    let change = Change { forget };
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
fn may_be_yes(question: &str) -> bool {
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
    /// `super::tests::memory_change_tests::an_unreadable_store_forgets_nothing_and_says_so`,
    /// `super::tests::decline_reply_tests::an_owner_decline_reply_declines_and_runs_no_model`.
    pub(super) async fn answered_without_model(
        &self,
        question: &str,
        asked_at: &str,
    ) -> Option<Result<String, AskError>> {
        let declined = crate::handoff::decline_reply(&self.home, self.origin, question).await;
        if declined.is_some() {
            return declined;
        }
        let key = self.thread_key.as_deref();
        let turn = turn_for(self.home.id(), None, key, question, self.origin);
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
        // In the turn, so a presence prompt sees whether it still runs.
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
/// reply, which says what was forgotten and what was not.
///
/// What: every drawer is read again and must hold the shown text before
/// [`approval::permission`] uses up the yes (with Touch ID where it asks for
/// it). Then one drawer after the other is read once more, because a prompt
/// can stay open for minutes, and deleted.
/// Test: `super::tests::memory_change_tests::a_fact_changed_since_the_question_is_kept`,
/// `super::tests::memory_change_tests::a_console_yes_without_touch_id_changes_nothing`.
async fn carry_out(home: &AssistantHome, turn: &AskTurn, id: &str, payload: Value) -> String {
    let assistant = home.id().as_str();
    let change = match serde_json::from_value::<Change>(payload.clone()) {
        Ok(change) if !change.forget.is_empty() => change,
        _ => {
            tracing::warn!(id, "ask: the payload of a memory change is not usable");
            return UNREAD_APPROVAL.into();
        }
    };
    let own = match own_palace(home) {
        Ok(own) => own,
        Err(e) => {
            tracing::warn!(error = %e, "ask: memory forget palace unavailable");
            return NOTHING_FORGOTTEN.into();
        }
    };
    for row in &change.forget {
        if let Err(line) = unchanged(assistant, &own, row).await {
            return line.into();
        }
    }
    let (ctx, action) = (ctx(home, turn, &own), id.to_string());
    let granted = tokio::task::spawn_blocking(move || {
        approval::permission(&ctx, CHANGE_KIND, &action, &payload)
    })
    .await;
    let (line, why) = match granted {
        Ok(Ok(_)) => return forget(assistant, &own, &change.forget).await,
        Ok(Err(e @ Refused::Presence { .. })) => (NO_PRESENCE, e.to_string()),
        Ok(Err(e)) => (NOT_USED, e.to_string()),
        Err(e) => (NOT_USED, e.to_string()),
    };
    tracing::warn!(error = %why, "ask: a yes to a memory change was refused");
    line.into()
}

/// Delete `rows`, in order, and say what happened.
///
/// What: stops at the first row that changed, that was not deleted, or whose
/// removal has no audit record (#13235: the next one would have none either).
/// The ids and raw reasons are logged only (#13439).
/// Test: `super::tests::memory_forget_tests::an_approved_forget_that_stops_partway_says_some_was_forgotten`,
/// `super::tests::memory_forget_tests::an_approved_forget_stops_at_a_removal_that_could_not_be_audited`,
/// `super::tests::memory_forget_tests::a_failed_delete_logs_no_removal`.
async fn forget(assistant: &str, own: &OwnPalace, rows: &[Shown]) -> String {
    for (n, row) in rows.iter().enumerate() {
        let (line, removed, why) = match unchanged(assistant, own, row).await {
            Err(line) => (line, false, "it could not be read as shown".to_string()),
            Ok(()) => match delete(assistant, &own.name, &row.id).await {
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
