//! The owner's turns in one chat thread: the source of a write approval
//! (#12453).
//!
//! Why: the owner permits one write action by typing a yes in the same chat
//! thread, never by a command outside the chat. Only text the owner wrote may
//! count: model text and tool results never reach this list.
//! What: [`AskTurn`] is the thread a tool call runs in plus the owner's
//! current message when it is not stored yet; only the ask engine makes one
//! that may propose or grant ([`AskTurn::from_engine`]). The engine sets it
//! around a turn with [`in_turn`] and a tool reads it with
//! [`AskTurn::current_or`]. [`owner_turns`] lists the thread's stored
//! user-role texts from the owner's channel (#12975), oldest first, then
//! that current message, each without the
//! window's naming request ([`WINDOW_NAME_REQUEST`]). [`is_yes`] is the one
//! accepted-yes rule. A plain ask may carry a window-thread key
//! ([`valid_thread_key`]); [`plain_thread_id`] gives its thread id.
//! Tests elsewhere in the crate grant through the real gate with
//! `test_support`.
//! Test: `super::approval::tests` (`src/ask/tests/approval_tests.rs`).

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Deserializer, Serialize};

use super::error::AskError;
use super::spoken::TurnInput;
use super::threads::{Origin, THREADS_DIR};
use super::turn_log::TurnLog;
use crate::assistants::AssistantInstanceId;
use crate::assistants::home::STORES_DIR;
use crate::handoff::architect::ask_thread_id;

/// The naming request the Trusty Assistants window appends to the owner's
/// text before it asks. A copy of `NAME_REQUEST` in
/// `prototype/chat/thread_names.py`; it is not the owner's text.
/// Test: `super::approval::tests::the_window_name_request_matches_the_python_source`.
pub const WINDOW_NAME_REQUEST: &str = "\n\n(Thread naming, not part of the question: end your reply with one last line of the form `thread-name: <a 2 to 6 word name for this conversation>`.)";

/// The request-format note the window appends before [`WINDOW_NAME_REQUEST`].
/// A copy of `FORMAT_NOTE` in `prototype/chat/owner_requests.py`; it is not
/// the owner's text (#13309).
/// Test: `super::tests::unbacked_claim_cases_tests::the_window_format_note_matches_the_python_source`.
pub const WINDOW_FORMAT_NOTE: &str = concat!(
    "\n\n(Owner requests, not part of the question: only when you need the owner's answer to continue, end ",
    "your reply with one fenced block of language ta-request holding one JSON object, for example\n",
    "```ta-request\n",
    r#"{"id": "pick-slot", "question": "Which slot?", "fields": [{"name": "slot", "label": "Slot", "#,
    r#""kind": "choice", "choices": ["am", "pm"], "required": true}]}"#,
    "\n```\n",
    "Keys: id, question, fields (1-12). Field keys: name, label, kind (text, choice or ",
    "bool), required; choices (1-20) for choice only. At most one per reply. It is the ",
    "last thing in the reply; only the thread-name line may follow. Your turn ends there; the answer comes ",
    "as your next question.)",
);

/// The shortcut note the window appends before [`WINDOW_FORMAT_NOTE`]. A copy
/// of `SHORTCUT_NOTE` in `prototype/chat/owner_requests.py`; it is not the
/// owner's text (#14459).
/// Test: `super::tests::unbacked_claim_cases_tests::the_window_format_note_matches_the_python_source`.
pub const WINDOW_SHORTCUT_NOTE: &str = concat!(
    "\n\n(Apple shortcuts, not part of the question: only when the owner asks for one of their shortcuts by name, ",
    "end your reply with the ta-request block described next, with the key shortcut in place of fields: ",
    r#"{"id": "run-timer", "question": "Start it?", "shortcut": {"name": "Tea timer", "text": "green"}}. "#,
    "text is handed to it: at most 4000 characters, may be empty. The owner sees both and decides; the result ",
    "comes as data, not as the owner's words.)",
);

/// Longest window-thread key accepted.
pub const MAX_THREAD_KEY_LEN: usize = 64;

tokio::task_local! {
    static ASK_TURN: AskTurn;
}

/// The entry point an ask came through, as its request names it (#12453).
///
/// Why: `ta ask` and the MCP chat tool reached the daemon with the same
/// request, so an MCP caller's "yes" counted as the owner's and granted a
/// pending write action. Each entry point now names itself, and only an
/// owner channel's turn may propose or grant.
/// What: the `origin` field of the ask request, snake case on the wire. A
/// value this build does not know reads as [`AskOrigin::Unknown`], so the
/// ask is still answered; [`AskOrigin::is_owner_channel`] is the one rule.
/// #12975: a request's own `origin` is read through [`wire_origin`], so it
/// never names [`AskOrigin::ChatOwner`]; the turn log reads it as written.
/// Test: `super::approval::tests::only_the_cli_origin_is_an_owner_channel`,
/// `super::approval::tests::a_chat_origin_is_not_an_owner_channel_and_grants_nothing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskOrigin {
    /// `ta ask` at the owner's terminal: the owner channel.
    Cli,
    /// The `ta mcp serve` tools (`chat`, `post_decision`): not the owner.
    Mcp,
    /// A `ta plan` tick posting a scheduled turn: not the owner.
    Plan,
    // #12453: M24 event turns (mail poller) are never the owner's channel.
    /// A channel event, such as arriving mail, posting a turn: not the owner.
    Event,
    // #13140: set by trusty-console, never by its client, for every ask it
    // cannot tie to the owner; the turn log and `about_me` name it.
    /// A trusty-console ask from anyone but the verified owner: not the owner.
    Chat,
    // #12975: made only by `AskRequest::channel_origin`, from a protocol 5
    // `chat` request carrying `owner_channel: true`; never parsed from a
    // request's own `origin` ([`wire_origin`]).
    /// The console's verified owner: an owner channel. #13321: its yes grants
    /// the kinds of `super::approval::presence::CHAT_YES_KINDS` with no
    /// prompt; any other kind needs a fresh presence proof at this Mac.
    ChatOwner,
    // #12797: posted by the plan runner when a keyed handoff finishes; its
    // text is the target's output, so the turn reads only.
    /// The plan runner reporting a finished handoff: not the owner.
    HandoffFinished,
    // #12800: posted by the plan runner for a plan with a check.
    /// A routine check reporting new items: not the owner. In a thread it runs
    /// with no tool (`super::check_turn`); anywhere else it reads only.
    Check,
    /// Any value this build does not know: not the owner.
    #[serde(other)]
    Unknown,
}

impl AskOrigin {
    /// Whether a turn sent from `origin` may count as the owner's.
    ///
    /// What: [`AskOrigin::Cli`] and (#12975) [`AskOrigin::ChatOwner`].
    /// `None` (an older client, which sends no origin) and every other
    /// value, [`AskOrigin::Chat`] included, are not. The console never
    /// sends `cli`: it sends `chat`, plus `owner_channel` for the verified
    /// owner login (#12975, trusty-console `owner_origin`); only the local
    /// `ta` client sends `cli`.
    /// Test: `super::approval::tests::only_the_cli_origin_is_an_owner_channel`,
    /// `crate::ask::tests::chat_owner_presence_tests::a_chat_owner_record_counts_as_an_owner_turn`,
    /// `crate::handoff::tests::notify_tests::a_finished_turn_origin_grants_no_owner_scope`.
    pub fn is_owner_channel(origin: Option<Self>) -> bool {
        // #12453: fail closed; no other value, and no absent one, is the owner.
        matches!(origin, Some(Self::Cli | Self::ChatOwner))
    }
}

/// An ask request's `origin`, as the daemon reads it off the wire.
///
/// Why: #12975 — [`AskOrigin::ChatOwner`] is an owner channel, so a client
/// able to name it would skip the console's owner check.
/// What: an optional [`AskOrigin`] read as the enum reads it, except that
/// `chat_owner` reads as [`AskOrigin::Unknown`]. The enum keeps its serde
/// name, so the turn log still writes and reads `chat_owner`.
/// Test: `crate::ask::daemon::tests::origin_tests::chat_owner_never_parses_from_the_wire_but_round_trips_in_the_log`.
pub(crate) fn wire_origin<'de, D>(deserializer: D) -> Result<Option<AskOrigin>, D::Error>
where
    D: Deserializer<'de>,
{
    let origin = Option::<AskOrigin>::deserialize(deserializer)?;
    Ok(origin.map(|origin| match origin {
        AskOrigin::ChatOwner => AskOrigin::Unknown,
        other => other,
    }))
}

/// Whether one ask turn is still running (#12975).
///
/// Why: a presence prompt can be answered after its turn was cancelled, and
/// a tool that writes inside its blocking hop would still write.
/// What: shared by every clone of one turn; [`in_turn`] marks it ended when
/// its future completes or is dropped. Never part of a turn's equality.
#[derive(Debug, Clone)]
struct TurnLife(Arc<AtomicBool>);

impl TurnLife {
    fn running() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
}

impl PartialEq for TurnLife {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for TurnLife {}

/// Marks a turn ended when dropped.
struct EndOnDrop(Arc<AtomicBool>);

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// The chat turn a tool call runs in.
///
/// `thread_id` is the real thread: [`plain_thread_id`] for a plain ask,
/// `thr_<16 hex>` for a thread file. `owner_text` is the owner's current
/// message when the thread's store does not hold it yet (a plain ask writes
/// its turn only after the answer); `None` when it is stored. `from_engine`
/// is set only by [`AskTurn::engine`]; any other turn can neither propose
/// nor grant. `owner_channel` (#12453) is cleared by
/// [`AskTurn::off_owner_channel`] for an ask that did not come through an
/// owner channel; such a turn can neither propose nor grant either. `origin`
/// is the request's origin, kept for the owner-action audit line; #13321: a
/// [`AskOrigin::ChatOwner`] yes grants the kinds of
/// `approval::presence::CHAT_YES_KINDS` with no Touch ID, any other kind only
/// with a presence proof (#12975). `life` says
/// whether the turn still runs ([`AskTurn::is_live`]). `approved_run`
/// (#12975) marks the run of an action the owner already approved
/// ([`AskTurn::for_approved_run`]); such a turn never proposes. `said` (#13600)
/// is the owner's current message, stored or not ([`AskTurn::said`]). The
/// fields are private so no caller sets them by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskTurn {
    thread_id: String,
    owner_text: Option<String>,
    from_engine: bool,
    owner_channel: bool,
    // #12453 control 5: read by `owner_audit`; #12975: and by the presence
    // step of a grant.
    origin: Option<AskOrigin>,
    life: TurnLife,
    approved_run: bool,
    said: Option<String>,
    // #14811: the client's mark; only `Typed` lets a chat yes skip Touch ID.
    input: Option<TurnInput>,
}

impl AskTurn {
    /// The engine's turn. #12453: called by `crate::ask::turn_for` and by
    /// `test_support` only.
    pub(in crate::ask) fn engine(thread_id: String, owner_text: Option<String>) -> Self {
        Self {
            thread_id,
            said: owner_text.clone(),
            owner_text,
            from_engine: true,
            owner_channel: true,
            origin: None,
            life: TurnLife::running(),
            approved_run: false,
            input: None,
        }
    }

    /// This turn, recording that its ask came from `origin` (#12453 control
    /// 5). Whether it may grant is [`AskTurn::off_owner_channel`]'s; #13321:
    /// a [`AskOrigin::ChatOwner`] yes grants the chat-yes kinds with no Touch
    /// ID and asks for presence for any other kind (#12975).
    /// Test: `super::approval::tests::an_owner_propose_and_grant_each_write_one_audit_line`.
    pub(in crate::ask) fn with_origin(mut self, origin: Option<AskOrigin>) -> Self {
        self.origin = origin;
        self
    }

    /// This turn, in which the owner said `said`: for a thread file, which
    /// holds the message already, so it is no [`AskTurn::owner_text`] (#13600).
    /// Test: `crate::ask::tests::memory_source_tests::a_turn_names_the_owners_message_only_where_he_wrote_it`.
    pub(in crate::ask) fn saying(mut self, said: Option<String>) -> Self {
        self.said = said;
        self
    }

    /// The owner's current message as the turn got it; `None` when the turn
    /// holds no text the owner wrote (#13600).
    /// Test: `crate::ask::tests::memory_source_tests::a_turn_names_the_owners_message_only_where_he_wrote_it`.
    pub(super) fn said(&self) -> Option<&str> {
        self.said.as_deref()
    }

    /// The origin the ask named, when [`AskTurn::with_origin`] recorded one.
    pub fn origin(&self) -> Option<AskOrigin> {
        self.origin
    }

    /// This turn, marked as the client marked its ask (#14811); `None` is no
    /// mark, which never lets a chat yes skip the Touch ID step.
    /// Test: `crate::ask::tests::chat_yes_tests::only_a_typed_chat_yes_grants_each_kind_with_no_prompt`.
    pub(in crate::ask) fn with_input(mut self, input: Option<TurnInput>) -> Self {
        self.input = input;
        self
    }

    /// How the owner gave this turn, when the client marked it (#14811).
    pub fn input(&self) -> Option<TurnInput> {
        self.input
    }

    /// This turn, marked as not from an owner channel (#12453).
    /// Test: `super::approval::tests::a_turn_off_the_owner_channel_can_neither_propose_nor_grant`.
    pub(in crate::ask) fn off_owner_channel(mut self) -> Self {
        self.owner_channel = false;
        self
    }

    /// The turn [`in_turn`] set for this task, else `fallback_thread` with
    /// `from_engine` false (a call outside an ask turn, or on a spawned task),
    /// which the gate refuses.
    /// Test: `super::approval::tests::the_engine_turn_reaches_a_tool_and_falls_back_outside_it`,
    /// `super::approval::tests::a_turn_not_from_the_engine_can_neither_propose_nor_grant`.
    pub fn current_or(fallback_thread: String) -> Self {
        ASK_TURN.try_with(Clone::clone).unwrap_or(Self {
            thread_id: fallback_thread,
            owner_text: None,
            said: None,
            from_engine: false,
            owner_channel: false,
            origin: None,
            life: TurnLife::running(),
            approved_run: false,
            input: None,
        })
    }

    /// The thread id of the turn [`in_turn`] set for this task, without the
    /// owner's message; `None` outside an ask turn (#12945).
    pub(super) fn current_thread_id() -> Option<String> {
        ASK_TURN.try_with(|turn| turn.thread_id.clone()).ok()
    }

    /// The thread id.
    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    /// Whether this turn's thread is a thread file. #13600: such a file holds
    /// one turn, so no yes can follow a question asked in it.
    /// Test: `crate::ask::tests::memory_change_tests::a_forget_of_one_memory_in_a_thread_file_asks_for_no_yes`.
    pub(super) fn in_thread_file(&self) -> bool {
        is_thread_file_id(&self.thread_id)
    }

    /// The owner's current message, when not stored yet.
    pub fn owner_text(&self) -> Option<&str> {
        self.owner_text.as_deref()
    }

    /// Whether the ask engine made this turn.
    pub fn from_engine(&self) -> bool {
        self.from_engine
    }

    /// Whether this turn's ask came through an owner channel (#12453).
    pub fn owner_channel(&self) -> bool {
        self.owner_channel
    }

    /// This turn, marked as the run of an action the owner already approved
    /// (#12975).
    ///
    /// Why: `ta approve` runs a stored call inside an owner `cli` turn; a
    /// call there with no approval id would otherwise record a proposal
    /// nobody saw.
    /// What: sets `approved_run`; both stores then refuse before they are
    /// opened: [`super::approval::propose`] for a write action and
    /// [`super::propose_handoff::ProposeHandoffTool`] for a handoff. Granting
    /// is unchanged.
    /// Test: `crate::ask::tests::chat_owner_presence_tests::run_approved_cannot_record_a_new_proposal`,
    /// `crate::ask::tests::tools_tests::propose_handoff_refuses_an_approved_run`.
    pub(in crate::ask) fn for_approved_run(mut self) -> Self {
        self.approved_run = true;
        self
    }

    /// Whether this turn runs an action the owner already approved (#12975).
    pub fn approved_run(&self) -> bool {
        self.approved_run
    }

    /// Whether the turn still runs: false once [`in_turn`]'s future for it
    /// completed or was dropped (#12975).
    /// Test: `crate::ask::tests::chat_owner_presence_tests::a_presence_granted_after_cancel_runs_nothing`.
    pub fn is_live(&self) -> bool {
        self.life.0.load(Ordering::SeqCst)
    }
}

/// Run `fut` with `turn` as the task's [`AskTurn`]. Tools run on the calling
/// task (trusty-code's loop awaits each dispatch in turn), so they see it; a
/// task spawned from there does not.
/// Test: `super::approval::tests::the_engine_turn_reaches_a_tool_and_falls_back_outside_it`.
pub async fn in_turn<F: Future>(turn: AskTurn, fut: F) -> F::Output {
    // #12975: the turn ends when this future completes or is dropped.
    let _ended = EndOnDrop(Arc::clone(&turn.life.0));
    ASK_TURN.scope(turn, fut).await
}

/// Whether `key` is a window-thread key: 1 to [`MAX_THREAD_KEY_LEN`] ASCII
/// letters, digits, `_` or `-`.
/// Test: `super::approval::tests::a_window_thread_key_is_validated`.
pub fn valid_thread_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_THREAD_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Refuse a window-thread key that is malformed or sent with a thread.
/// Test: `super::approval::tests::a_window_thread_key_is_validated`.
pub(super) fn check_thread_key(key: Option<&str>, threaded: bool) -> Result<(), AskError> {
    match key {
        None => Ok(()),
        Some(_) if threaded => Err(AskError::InvalidThreadKey(
            "a thread ask takes no window-thread key".into(),
        )),
        Some(k) if valid_thread_key(k) => Ok(()),
        Some(_) => Err(AskError::InvalidThreadKey(format!(
            "it must be 1 to {MAX_THREAD_KEY_LEN} ASCII letters, digits, `_` or `-`"
        ))),
    }
}

/// The plain-ask thread of `instance`: `ask_thread_id(instance)`, or that
/// plus `:<key>` for a window-thread key.
/// Test: `super::approval::tests::a_yes_carrying_another_window_key_grants_nothing`.
pub fn plain_thread_id(instance: &AssistantInstanceId, key: Option<&str>) -> String {
    match key {
        Some(key) => format!("{}:{key}", ask_thread_id(instance)),
        None => ask_thread_id(instance),
    }
}

/// `text` without the window's naming request, when it ends with exactly it.
/// #13225: also strips stored questions for the turn log and its replay.
/// Test: `super::tests::turn_log_tests::replay_drops_the_naming_request_and_name_line`.
pub(crate) fn owner_part(text: &str) -> &str {
    text.strip_suffix(WINDOW_NAME_REQUEST).unwrap_or(text)
}

/// `text` without the naming request, the request-format note and the
/// shortcut note, as `strip_request` in `prototype/chat/thread_names.py`
/// strips a window ask. #14459: each note may be absent, so the ask of a chat
/// server from before the shortcut note is stripped too.
/// #13309: the claim guard reads only the owner's own words.
/// #12850: so does the choice of an engine task read.
/// Test: `super::tests::unbacked_claim_cases_tests::a_window_ask_match_or_count_with_no_call_is_replaced`.
pub(crate) fn owner_question(text: &str) -> &str {
    let text = owner_part(text);
    let text = text.strip_suffix(WINDOW_FORMAT_NOTE).unwrap_or(text);
    text.strip_suffix(WINDOW_SHORTCUT_NOTE).unwrap_or(text)
}

/// The words of an owner turn that may answer a pending action: `turn`, a
/// text from [`owner_turns`] or an [`owner_part`], without the notes the
/// window appends.
///
/// Why: every ask the window sends ends with [`WINDOW_SHORTCUT_NOTE`],
/// [`WINDOW_FORMAT_NOTE`] and the naming request, so a typed yes was no yes.
/// What: strips one exact [`WINDOW_FORMAT_NOTE`] at the end and then, only
/// after that one, one exact [`WINDOW_SHORTCUT_NOTE`] (a chat server from
/// before it sends none). Any other text comes back whole. Stricter than
/// [`owner_question`]: no second naming request and no shortcut note alone
/// come off. [`owner_turns`] keeps the notes, because a stored proposal's
/// position hashes those texts.
/// Test: `super::tests::window_yes_tests::a_typed_yes_as_the_window_sends_it_grants`,
/// `super::tests::window_yes_tests::a_note_lookalike_after_a_yes_grants_nothing`,
/// `super::tests::window_decline_tests::a_typed_decline_as_the_window_sends_it_declines_that_item`.
// #14561: `crate::handoff::decline_reply` reads a typed decline through it.
pub(crate) fn answer_words(turn: &str) -> &str {
    match turn.strip_suffix(WINDOW_FORMAT_NOTE) {
        Some(text) => text.strip_suffix(WINDOW_SHORTCUT_NOTE).unwrap_or(text),
        None => turn,
    }
}

/// Whether `text` is the owner's yes to write action `id`.
///
/// What: trimmed, one trailing `.` or `!` dropped, compared case-insensitively:
/// exactly `yes`, or `yes` then whitespace then exactly `id`. Anything else,
/// such as `yes but change the subject` or `yes <another id>`, is not a yes.
/// The gate passes `answer_words` of the owner's turn.
/// Test: `super::approval::tests::only_a_bare_yes_or_yes_with_the_id_is_a_yes`.
pub fn is_yes(text: &str, id: &str) -> bool {
    let text = text.trim();
    let text = text.strip_suffix(['.', '!']).unwrap_or(text).trim_end();
    let lower = text.to_lowercase();
    match lower.strip_prefix("yes") {
        Some("") => true,
        Some(rest) => rest.starts_with(char::is_whitespace) && rest.trim() == id.to_lowercase(),
        None => false,
    }
}

/// The owner's texts in `turn`'s thread, oldest first, then
/// `turn.owner_text`, each without [`WINDOW_NAME_REQUEST`].
///
/// Why: a write approval counts owner turns, so a record another channel
/// logged in the same thread must never count as one (#12975).
/// What: a plain-ask thread ([`plain_thread_id`]) reads `ask-turns.jsonl`
/// strictly and keeps the `question` of each record with the same window
/// key (none for the instance thread) whose recorded origin is an owner
/// channel ([`AskOrigin::is_owner_channel`]: `cli` or `chat_owner`), never its
/// `answer`. A record with no origin or any other origin is dropped, so a
/// proposal whose position counted such a record no longer matches and is
/// refused. A
/// `thr_<16 hex>` thread reads its file and keeps each turn's `text`, never
/// its `reply`, and only when the owner started it (`owner` or `branch`);
/// an Architect, task or event thread has no owner turns. Any other thread
/// id, a bad instance id, or an unreadable or corrupt store is an error:
/// the caller refuses.
/// Test: `super::approval::tests::an_unreadable_thread_store_is_refused`,
/// `super::approval::tests::a_yes_in_model_text_or_a_tool_result_never_grants`,
/// `super::approval::tests::a_yes_in_an_architect_thread_never_grants`,
/// `super::approval::tests::a_yes_carrying_another_window_key_grants_nothing`,
/// `super::approval::tests::a_planted_yes_from_a_non_owner_turn_is_never_an_owner_turn`,
/// `super::approval::tests::a_proposal_that_counted_a_non_owner_turn_is_refused_after_the_filter`,
/// `crate::ask::tests::chat_owner_presence_tests::a_chat_owner_yes_in_a_thread_file_is_refused`,
/// `crate::ask::tests::approved_write_tests::a_planted_yes_cannot_approve_a_wa_action_through_run_approved`.
pub(crate) fn owner_turns(
    home: &Path,
    instance: &str,
    turn: &AskTurn,
) -> Result<Vec<String>, String> {
    let id = AssistantInstanceId::new(instance).map_err(|e| e.to_string())?;
    let stores = home.join(STORES_DIR);
    let base = ask_thread_id(&id);
    let key = if turn.thread_id == base {
        Some(None)
    } else {
        turn.thread_id
            .strip_prefix(&format!("{base}:"))
            .filter(|k| valid_thread_key(k))
            .map(Some)
    };
    let mut texts = if let Some(key) = key {
        TurnLog::in_stores(&stores)
            .read()
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|t| t.thread_key.as_deref() == key)
            // #12975: only a record from the owner's channel is an owner turn.
            .filter(|t| AskOrigin::is_owner_channel(t.origin))
            .map(|t| t.question)
            .collect()
    } else if is_thread_file_id(&turn.thread_id) {
        // #12975 criterion 13: a thread file records no turn's origin.
        if turn.origin == Some(AskOrigin::ChatOwner) {
            return Err(format!(
                "`{}` is a thread file, which records no turn's origin, so an owner \
                 chat turn cannot approve in it",
                turn.thread_id
            ));
        }
        thread_file_turns(&stores, &turn.thread_id)?
    } else {
        return Err(format!(
            "`{}` is not a chat thread of `{instance}`",
            turn.thread_id
        ));
    };
    texts.extend(turn.owner_text.iter().cloned());
    Ok(texts.iter().map(|t| owner_part(t).to_string()).collect())
}

/// `thr_` and 16 lower-case hex digits, as `threads::thread_id` makes.
fn is_thread_file_id(id: &str) -> bool {
    id.strip_prefix("thr_").is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// The fields of a thread file this module reads.
#[derive(Deserialize)]
struct ThreadFile {
    origin: Origin,
    turns: Vec<ThreadFileTurn>,
}

#[derive(Deserialize)]
struct ThreadFileTurn {
    text: String,
}

/// The owner texts of thread file `id`: each turn's `text` when the owner
/// started the thread, else none.
///
/// #12975: a thread file holds no per-turn origin, so its safety for an
/// approval rests on `ThreadStore::begin` writing one turn per file: a
/// repeated key returns the stored reply and never appends a second turn,
/// so a yes can only arrive as a new thread, whose id no proposal names.
/// An [`AskOrigin::ChatOwner`] turn is refused before this read
/// (criterion 13), until a per-turn marker exists.
fn thread_file_turns(stores: &Path, id: &str) -> Result<Vec<String>, String> {
    let path = stores.join(THREADS_DIR).join(format!("{id}.json"));
    let raw = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let thread: ThreadFile =
        serde_json::from_slice(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(match thread.origin {
        Origin::Owner | Origin::Branch => thread.turns.into_iter().map(|t| t.text).collect(),
        // #12453: an event thread's text is mail data, never the owner's yes.
        Origin::Architect | Origin::Task | Origin::Event => Vec::new(),
    })
}

/// The one test seam for granting through the gate's real code (#12453).
///
/// Why: write tools' tests (mail, calendar, workspace) need an approved
/// action, and `ta approve` no longer approves one. These helpers write what
/// the engine writes; [`super::approval::permission`] still applies the yes
/// rule. Compiled only under `cfg(test)`, so production code cannot make an
/// engine turn by hand. Any test in this crate reaches them as
/// `crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn}`;
/// run the tool inside `crate::ask::owner_turns::in_turn(engine_turn(..), fut)`.
/// What: a draft turn is `in_turn(engine_turn(thread, Some(ask)), call)`,
/// then `log_owner_turn(home, key, ask, reply)`; the yes turn is
/// `in_turn(engine_turn(thread, Some("yes")), call_with_id)`.
/// Test: `super::approval::tests::a_bare_yes_after_the_draft_is_permitted_once`.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;

    use super::{AskOrigin, AskTurn};
    use crate::ask::turn_log::{TurnLog, TurnRecord};
    use crate::assistants::home::STORES_DIR;

    /// An engine turn in `thread_id` whose current owner message is
    /// `owner_text` (`None`: every owner message is stored).
    pub(crate) fn engine_turn(thread_id: &str, owner_text: Option<&str>) -> AskTurn {
        AskTurn::engine(thread_id.to_string(), owner_text.map(str::to_string))
    }

    /// Log a finished plain-ask turn in instance home `home`, as the engine
    /// does after the answer from the owner's `cli` channel; `thread_key` is
    /// the window-thread key.
    pub(crate) fn log_owner_turn(
        home: &Path,
        thread_key: Option<&str>,
        question: &str,
        answer: &str,
    ) {
        // #12975: an owner turn records the owner's channel, or it is not one.
        let record = TurnRecord::now(question, answer)
            .with_thread_key(thread_key.map(str::to_string))
            .with_origin(Some(AskOrigin::Cli));
        TurnLog::in_stores(&home.join(STORES_DIR))
            .append(&record)
            .expect("log an owner turn");
    }
}
