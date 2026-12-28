//! Messages from an assistant to the Architect, and what became of them
//! (#14492).
//!
//! Why: the owner asks the CTO Assistant in the chat for a message to the
//! Architect. He asked for it, so it takes no extra tap; for that reason the
//! code, not the model, decides whether he asked, writes the `Task:` line and
//! the sender, and shows what went.
//! What:
//! - [`AskEngine::architect_offer`] — whether this turn gets the tools: the
//!   home's `config.toml` says `[architect] messages = true`, and the turn is
//!   the owner's own ask (`AskEngine::reader`). No other home, and no
//!   check, plan, event, mail, digest, handoff or shortcut turn, has them.
//! - [`asks_for_a_message`] — whether the owner's own words ask for a message
//!   to the Architect. Only then is [`MESSAGE_ARCHITECT_TOOL_NAME`] there.
//! - [`MessageArchitectTool`] — sends one message per turn through
//!   [`send_once`], under a key made from the chat thread, the place of the
//!   question in it and the question ([`turn_key`]).
//! - [`ArchitectRequestsTool`] — the home's own requests with their states.
//! - [`with_receipt`] — adds the exact text and its id to the answer, or that
//!   nothing went. When the owner names the Architect and the send tool is not
//!   there, [`HOW_TO_ASK`] is added instead.
//!
//! Test: `super::tests::architect_messages_tests` — the whole module.

use std::fmt;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::AskEngine;
use super::live_state::ToolCallRecord;
use super::owner_turns::{AskTurn, owner_question, owner_turns};
use super::writing::with_note;
use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;
use crate::handoff::architect::ArchitectEnvelope;
use crate::handoff::architect_requests::{
    ArchitectPort, Draft, Outcome, Request, is_task_id, listing, send_once,
};

/// The tool that sends one message.
pub const MESSAGE_ARCHITECT_TOOL_NAME: &str = "message_architect";

/// The tool that lists this assistant's requests.
pub const ARCHITECT_REQUESTS_TOOL_NAME: &str = "architect_requests";

/// The longest text the model may send, in characters.
pub const MAX_MESSAGE_CHARS: usize = 2000;

/// The start of the receipt of a message that went. The chat server looks for
/// it to know that a thread may get an answer (`prototype/chat/drawer_routes.py`
/// `SENT_MARK`).
pub const SENT_MARK: &str = "Sent to the Architect (id ";

/// The start of the receipt when the message of this question went in an
/// earlier turn; the chat server looks for it too.
pub const EARLIER_MARK: &str = "Nothing was sent now; this message already went earlier (id ";

/// The receipt when the turn was asked for a message and none went.
pub const NOTHING_SENT: &str = "No message went to the Architect in this turn.";

/// The start of the text the chat server makes from an answered form
/// (`prototype/chat/owner_requests.py` `ANSWER_HEAD`); the model named the
/// form's fields, so it is not the owner's own wording.
const FORM_ANSWER: &str = "Answer to request ";

/// The reply's last line when the owner names the Architect and the words are
/// no request [`asks_for_a_message`] takes.
pub const HOW_TO_ASK: &str = "This turn sent nothing to the Architect. To send a message, begin \
                              with: Ask the Architect …";

/// What ends a line, in any script.
const LINE_ENDS: [char; 7] = [
    '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
];

/// The end of a sentence; a point inside a name or a number is none.
static SENTENCE_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.!?]+(?:\s|$)").expect("static regex"));

/// A request for a message: a verb that opens the sentence, or follows a
/// polite or joining lead, and the Architect as the one who gets it.
static ASKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:^|[,;]|\b(?:and|then|please|now|also|just|ok|okay|you(?: to| should| must)?",
        r"|want to|like to|let['’]s)\b)\s*",
        r"(?P<ask>(?:ask|tell|message|inform|notify|ping|remind|let|write|send|answer)\s+",
        r"(?:the\s+)?architect\b",
        r"|(?:send|write|forward|pass|give|post|say|reply|put)\b.{0,160}?\bto\s+(?:the\s+)?architect\b)",
        r"(?P<of>['’]s\b)?",
    ))
    .expect("static regex")
});

/// A sentence that asks what was done, not for something to be done.
static A_QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^\s*(?:(?:and|so|but)\s+)?(?:did|does|do\s+(?:you|we|i|they)|have|has|had|was|were",
        r"|is|are|when|why|what|which|who|whom|how|where)\b",
    ))
    .expect("static regex")
});

/// Words in the clause of the verb, or in the request itself, that turn it
/// into a refusal, a report or a condition.
static NOT_A_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:not|never|without|did|had|have|(?:if|when|before|until)\s+you)\b|n['’]t\b",
    )
    .expect("static regex")
});

/// Words that say somebody else's text may follow.
static OTHERS_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:says?|said|saying|writes|wrote|written|wants|asks|asked|tells|told|reads",
        r"|quotes?|quoted|translate|summari[sz]e|sum\s+up|e-?mails?|mails?|letter|page|article",
        r"|document|according)\b",
    ))
    .expect("static regex")
});

/// Words between "send" and "to the Architect" that make the Architect a part
/// of what is sent ("Send me what Anna wrote to the Architect").
static ABOUT_HIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:me|us|says?|said|wrote|writes|sent|told|asked|gave|went)\b")
        .expect("static regex")
});

/// The Architect by name, not any architect.
static NAMED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i:\bthe\s+architect\b)|\bArchitect\b").expect("static regex"));

/// The part of `question` that is surely the owner's own words.
///
/// What: the first line without the window's notes, up to the first colon or
/// quote mark: after either, the words are often somebody else's. An
/// apostrophe is a quote mark unless it follows a letter or a digit. A quoted
/// line and an answered form give nothing.
fn own_words(question: &str) -> &str {
    let text = owner_question(question).trim();
    let line = text.split(LINE_ENDS).next().unwrap_or_default();
    if line.starts_with('>') || line.starts_with(FORM_ANSWER) {
        return "";
    }
    let mut before = ' ';
    for (i, c) in line.char_indices() {
        let others = match c {
            ':' | '：' | '"' | '“' | '”' | '„' | '‟' | '«' | '»' | '‹' | '›' | '`' | '´' | '‘'
            | '‚' | '‛' | '＂' | '「' | '『' => true,
            '\'' | '’' | '＇' => !before.is_alphanumeric(),
            _ => false,
        };
        if others {
            return &line[..i];
        }
        before = c;
    }
    line
}

/// Whether the owner's own words in `question` ask for a message to the
/// Architect.
///
/// Why: a page, a mail or a tool result can hold "ask the Architect"; only
/// the owner's typed request may open the send tool, and the model must not
/// be the one who decides that. It misses a request rather than takes another
/// person's words for one; [`HOW_TO_ASK`] then tells the owner what to write.
/// What: reads [`own_words`] only. One sentence must match [`ASKS`] and be no
/// [`A_QUESTION`]. No [`OTHERS_WORDS`] may stand before the verb, in this or
/// an earlier sentence, no [`NOT_A_REQUEST`] word in its clause, and no
/// [`ABOUT_HIM`] word in the request.
/// Test: `super::tests::architect_messages_tests::only_the_owners_own_request_opens_the_tool`.
pub fn asks_for_a_message(question: &str) -> bool {
    for sentence in SENTENCE_END.split(own_words(question)) {
        let asks = ASKS.captures_iter(sentence).any(|c| {
            let ask = c.name("ask").map_or(0..0, |m| m.range());
            let (before, ask) = (&sentence[..ask.start], &sentence[ask]);
            let clause = before.rsplit([',', ';']).next().unwrap_or(before);
            c.name("of").is_none()
                && !OTHERS_WORDS.is_match(before)
                && !NOT_A_REQUEST.is_match(clause)
                && !NOT_A_REQUEST.is_match(ask)
                && !ABOUT_HIM.is_match(ask)
        });
        if asks && !A_QUESTION.is_match(sentence) {
            return true;
        }
        if OTHERS_WORDS.is_match(sentence) {
            return false;
        }
    }
    false
}

/// What a turn may do with the Architect.
#[derive(Clone)]
pub struct ArchitectOffer {
    port: Arc<ArchitectPort>,
    /// The owner asked for a message.
    asked: bool,
}

impl fmt::Debug for ArchitectOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ArchitectOffer {{ asked: {} }}", self.asked)
    }
}

impl PartialEq for ArchitectOffer {
    fn eq(&self, other: &Self) -> bool {
        self.asked == other.asked && Arc::ptr_eq(&self.port, &other.port)
    }
}

impl Eq for ArchitectOffer {}

impl AskEngine {
    /// Reach the Architect through `port` (the test seam).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_architect(mut self, port: Arc<ArchitectPort>) -> Self {
        self.architect = Some(port);
        self
    }

    /// What this ask may do with the Architect; `None` registers no tool.
    ///
    /// What: the setting comes from the home's file alone, and the owner
    /// decision is [`Self::reader`]'s, the one every other check uses.
    /// Test: `super::tests::architect_messages_tests::a_home_without_the_setting_has_neither_tool`,
    /// `super::tests::architect_messages_tests::no_turn_but_the_owners_has_the_tools`.
    pub(super) fn architect_offer(&self, question: &str) -> Option<ArchitectOffer> {
        if !self.reader().owner {
            return None;
        }
        // An unreadable file is off; the ask itself reports the error.
        let config = read_home_config(&self.home).ok().flatten()?;
        config.architect.messages.then(|| ArchitectOffer {
            port: self
                .architect
                .clone()
                .unwrap_or_else(|| Arc::new(ArchitectPort::live())),
            asked: asks_for_a_message(question),
        })
    }

    /// `answer` with the receipt of this turn's message ([`with_receipt`]), or
    /// with [`HOW_TO_ASK`] when the owner names the Architect without a request.
    /// Test: `super::tests::architect_messages_tests::a_missed_request_says_how_to_ask`.
    pub(super) fn architect_receipt(
        &self,
        answer: String,
        question: &str,
        calls: &[ToolCallRecord],
    ) -> String {
        match self.architect_offer(question) {
            Some(offer) if offer.asked => with_receipt(answer, calls),
            Some(_) if NAMED.is_match(owner_question(question)) => add_note(&answer, HOW_TO_ASK),
            _ => answer,
        }
    }
}

/// Register the tools `offer` allows.
/// Test: `super::tests::architect_messages_tests::only_the_owners_own_request_opens_the_tool`.
pub(super) fn register(
    registry: &mut ToolRegistry,
    home: &AssistantHome,
    offer: Option<&ArchitectOffer>,
) {
    let Some(offer) = offer else { return };
    registry.register(Arc::new(ArchitectRequestsTool {
        home: home.clone(),
        port: Arc::clone(&offer.port),
    }));
    if offer.asked {
        let tool = MessageArchitectTool::new(home.clone(), Arc::clone(&offer.port));
        registry.register(Arc::new(tool));
    }
}

/// The key of the turn that asked: the same for a retry of it, another one
/// for every other turn.
///
/// What: a digest of the thread, the place of the question among the
/// thread's stored owner turns, and the question. A question the owner sent
/// again with nothing in between keeps the place of the first one, because a
/// client that lost the reply sends it just like that.
///
/// # Errors
///
/// The stored turns cannot be read, so a repeat could not be told.
/// Test: `super::tests::architect_messages_tests::a_repeated_turn_does_not_send_again`.
fn turn_key(home: &AssistantHome, turn: &AskTurn) -> Result<String, String> {
    let texts = owner_turns(home.path(), home.id().as_str(), turn)?;
    let texts: Vec<&str> = texts.iter().map(|t| owner_question(t).trim()).collect();
    let last = texts.last().ok_or("the turn has no question")?;
    let place = texts.len() - texts.iter().rev().take_while(|t| *t == last).count();
    let seed = format!("{}\n{place}\n{last}", turn.thread_id());
    Ok(format!("{:x}", Sha256::digest(seed.as_bytes())))
}

/// Whether some line of `text` reads as a `Task:` line.
///
/// What: only letters, digits and colons of a line are looked at, so marks,
/// spaces and invisible characters before or inside it change nothing.
/// Test: `super::tests::architect_messages_tests::a_text_cannot_carry_a_second_task_line`.
fn has_task_line(text: &str) -> bool {
    text.split(LINE_ENDS).any(|line| {
        let bare = line
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ':' | '：'));
        let bare = bare.collect::<String>().to_lowercase();
        bare.starts_with("task:") || bare.starts_with("task：")
    })
}

/// The whole message for the model's `text`, or why it is refused.
///
/// What: `Task: <id>` or `Task: new`, then the text as given. The text is
/// refused, never repaired, so what the owner sees is what the model wrote.
/// Test: `super::tests::architect_messages_tests::the_code_writes_the_task_line`,
/// `super::tests::architect_messages_tests::a_text_cannot_carry_a_second_task_line`,
/// `super::tests::architect_messages_tests::a_long_or_empty_text_is_refused`.
fn message(text: &str, task: Option<&str>) -> Result<String, String> {
    if let Some(id) = task.filter(|id| !is_task_id(id)) {
        let id: String = id.chars().take(40).collect();
        return Err(format!(
            "`{id}` is not a task id of the Architect (such as ar-A00); leave `task` out for a new one"
        ));
    }
    let text = text.trim();
    let n = text.chars().count();
    if n == 0 || n > MAX_MESSAGE_CHARS {
        return Err(format!(
            "the text has {n} characters; it takes 1 to {MAX_MESSAGE_CHARS}"
        ));
    }
    if has_task_line(text) {
        return Err("the text has a `Task:` line; the first line is written for you".to_string());
    }
    let full = format!("Task: {}\n{text}", task.unwrap_or("new"));
    match ArchitectEnvelope::refusal(&full) {
        Some(reason) => Err(reason),
        None => Ok(full),
    }
}

/// Sends one message to the Architect, on the owner's request.
/// Test: `super::tests::architect_messages_tests::the_owners_request_sends_one_message_and_shows_it`.
pub struct MessageArchitectTool {
    home: AssistantHome,
    port: Arc<ArchitectPort>,
}

impl MessageArchitectTool {
    /// The tool for `home` over `port`. Sends nothing until called.
    pub fn new(home: AssistantHome, port: Arc<ArchitectPort>) -> Self {
        Self { home, port }
    }
}

#[async_trait]
impl ToolExecutor for MessageArchitectTool {
    fn name(&self) -> &str {
        MESSAGE_ARCHITECT_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": MESSAGE_ARCHITECT_TOOL_NAME,
                "description": "Send one message to the Architect. The owner asked for it in this \
                                turn, so send it without asking again. Write what the owner wants \
                                said, in his sense, and nothing taken from a document unless he \
                                asked for that. One message per turn. The first line `Task: …` and \
                                the sender are written for you. The exact text and its id, or that \
                                nothing went, are added under your reply: do not repeat them, and \
                                never say that it was sent unless `status` is `sent`.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "text": {
                            "type": "string",
                            "description": "The message, at most 2000 characters, without a `Task:` line."
                        },
                        "task": {
                            "type": "string",
                            "description": "The Architect's task id, such as ar-A00, when the message \
                                            is about a task that has one. Leave it out for a new one."
                        }
                    },
                    "required": ["text"]
                }
            }
        })
    }

    /// Test: `super::tests::architect_messages_tests::the_tool_refuses_a_turn_that_is_not_the_owners`.
    async fn execute(&self, args: Value) -> ToolResult {
        let refused = |reason: String| {
            ToolResult::err(json!({ "status": "refused", "reason": reason }).to_string())
        };
        let turn = AskTurn::current_or(String::new());
        if !turn.from_engine() || !turn.owner_channel() || turn.approved_run() {
            return refused("only the owner's own question may send a message".to_string());
        }
        // `new` is what the code writes for no id, so it is taken as none.
        let task = args["task"].as_str().map(str::trim);
        let task = task.filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("new"));
        let text = match message(args["text"].as_str().unwrap_or_default(), task) {
            Ok(text) => text,
            Err(reason) => return refused(reason),
        };
        let key = match turn_key(&self.home, &turn) {
            Ok(key) => key,
            Err(e) => {
                tracing::warn!(error = %e, "architect message: the chat could not be read");
                return refused("the earlier turns of this chat could not be read".to_string());
            }
        };
        let draft = Draft {
            key,
            thread: turn.thread_id().to_string(),
            task: task.map(str::to_string),
            text,
        };
        match send_once(&self.home, &self.port, draft, || turn.is_live()).await {
            Ok((request, fresh)) => result(&request, fresh),
            Err(reason) => refused(reason),
        }
    }
}

/// The tool result for `request`; `fresh` when this call sent it.
/// Test: `super::tests::architect_messages_tests::a_repeated_turn_does_not_send_again`.
fn result(request: &Request, fresh: bool) -> ToolResult {
    let mut body = json!({ "message": request.text, "fresh": fresh });
    match &request.outcome {
        Outcome::Sent { id } => {
            body["status"] = json!(if fresh { "sent" } else { "sent_earlier" });
            body["id"] = json!(id);
            if !fresh {
                body["note"] = json!(
                    "nothing was sent now: this question already sent this message. A second \
                     message needs a new question of the owner"
                );
            }
            ToolResult::ok(body.to_string())
        }
        Outcome::NotSent { reason } => {
            body["status"] = json!("not_sent");
            body["reason"] = json!(reason);
            ToolResult::err(body.to_string())
        }
        Outcome::Unknown { reason } => {
            body["status"] = json!("unknown");
            body["reason"] = json!(reason);
            body["note"] = json!("it may have been sent; it is not sent again");
            ToolResult::err(body.to_string())
        }
    }
}

/// `answer` with what became of the message the owner asked for.
///
/// Why: the owner must see the exact text and its id, and a model that says
/// "sent" after a failure must not have the last word.
/// What: written from the records of the turn's tool calls. "Sent" only when a
/// call of this turn sent it; a message of an earlier turn says that nothing
/// went now. Either, or one that may have gone, wins over a refused try before
/// or after it.
/// Test: `super::tests::architect_messages_tests::the_owners_request_sends_one_message_and_shows_it`,
/// `super::tests::architect_messages_tests::a_repeated_turn_does_not_send_again`,
/// `super::tests::architect_messages_tests::a_failed_send_says_so`.
fn with_receipt(answer: String, calls: &[ToolCallRecord]) -> String {
    let results: Vec<Value> = calls
        .iter()
        .filter(|c| c.name == MESSAGE_ARCHITECT_TOOL_NAME)
        .filter_map(|c| serde_json::from_str(&c.text).ok())
        .collect();
    let with = |status: &str| results.iter().find(|r| r["status"] == status);
    let shown = |r: &Value| {
        let text = r["message"].as_str().unwrap_or_default();
        text.lines().map(|l| format!("> {l}\n")).collect::<String>()
    };
    let went = |mark: &str, r: &Value| {
        let id = r["id"].as_str().unwrap_or_default();
        format!("{mark}{id}):\n\n{}", shown(r))
    };
    let note = if let Some(r) = with("sent") {
        went(SENT_MARK, r)
    } else if let Some(r) = with("sent_earlier") {
        went(EARLIER_MARK, r)
    } else if let Some(r) = with("unknown") {
        let head = "This message may have been sent to the Architect. It has no id, and it is not \
                    sent again:";
        format!("{head}\n\n{}", shown(r))
    } else if let Some(r) = results.last() {
        let reason = r["reason"].as_str().unwrap_or("no reason was given");
        format!("Not sent to the Architect: {reason}")
    } else {
        NOTHING_SENT.to_string()
    };
    add_note(&answer, note.trim_end())
}

/// `answer` with `note` before a closing request form or thread-name line,
/// which must stay last.
/// Test: `super::tests::architect_messages_tests::the_receipt_goes_before_a_closing_form`.
fn add_note(answer: &str, note: &str) -> String {
    match answer.rfind("\n```ta-") {
        Some(i) => format!("{}\n\n{note}\n{}", answer[..i].trim_end(), &answer[i..]),
        None => with_note(answer, note),
    }
}

/// Lists this home's requests to the Architect; changes nothing.
/// Test: `super::tests::architect_messages_tests::the_owner_can_ask_what_is_open`.
pub struct ArchitectRequestsTool {
    home: AssistantHome,
    port: Arc<ArchitectPort>,
}

#[async_trait]
impl ToolExecutor for ArchitectRequestsTool {
    fn name(&self) -> &str {
        ARCHITECT_REQUESTS_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": ARCHITECT_REQUESTS_TOOL_NAME,
                "description": "List the messages you sent to the Architect for the owner, newest \
                                first, each with its state now: waiting, answered, closed, not \
                                sent, may have been sent, or not known. Call it when the owner \
                                asks what is open with the Architect or what he answered. It only \
                                reads.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "description": "One message id, to get that request with its full texts."
                        }
                    }
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let turn = AskTurn::current_or(String::new());
        let only = args["id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let only = only.map(str::to_string);
        let (home, port) = (self.home.clone(), Arc::clone(&self.port));
        // The reply file is large, so it is read off the async threads.
        let read = tokio::task::spawn_blocking(move || {
            listing(&home, &port.folder, turn.thread_id(), only.as_deref())
        });
        match read.await {
            Ok(Ok(list)) => ToolResult::ok(list.to_string()),
            Ok(Err(reason)) => ToolResult::err(format!("{ARCHITECT_REQUESTS_TOOL_NAME}: {reason}")),
            Err(e) => {
                tracing::warn!(error = %e, "architect requests: the read did not finish");
                ToolResult::err(format!(
                    "{ARCHITECT_REQUESTS_TOOL_NAME}: the read did not finish"
                ))
            }
        }
    }
}
