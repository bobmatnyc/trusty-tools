//! Tool-call logging, the live-state read and the answer check for one ask
//! turn (#12830).
//!
//! Why: after replayed turns a model answered a live-state question (the
//! first open task) from the replayed history: a stale title, an invented id
//! and no tool call. The ask path logged no tool call, so a run could not
//! show whether a tool was used.
//! What:
//! - [`logged`] wraps every registered tool so each call is logged as
//!   [`tool_call_log_line`] and its result kept for the turn ([`ToolCalls`]).
//! - [`wanted_tools`] is the conservative live-state test: the question names
//!   a [`LIVE_TOPICS`] tool, or holds a topic word and a [`STATE_CUES`] word.
//! - [`corrective_prompt`] is the one extra user turn the engine sends when
//!   such a question's connector is registered and the model did not call it.
//! - [`guard_answer`] settles the answer: a live-state question whose
//!   connector was not read successfully gets a plain "cannot read live
//!   state" reply ([`unread_reply`]); otherwise, on a turn that read a live
//!   connector, each id or title the answer claims that the connector, the
//!   question and the instructions do not contain is replaced at its own span
//!   by [`UNVERIFIED`], outside fenced code ([`claims`]).
//!
//! Evidence is only the live connectors' successful results, the question and
//! the instructions. Replayed turns, the recall block and `okg_search` results
//! are history, not live state, so an id they hold is marked unverified.
//! Test: `super::tests::live_state_tests`, `super::tests::live_state_unit_tests`.

use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

/// The server logged for a tool the ask engine provides itself.
pub const BUILTIN_SERVER: &str = "ta";

/// What replaces an id or title no live connector returned this turn.
pub const UNVERIFIED: &str = "[unverified]";

/// Appended to an answer that had a value replaced by [`UNVERIFIED`].
pub const UNVERIFIED_NOTE: &str = "I cannot read live state for the items marked [unverified]: \
     no tool call in this turn returned them, so they may be stale or wrong.";

/// Live-state topics: the question words that name one, and the connector
/// tool (server, tool) that reads it. Deliberately short (#12830).
pub const LIVE_TOPICS: &[(&[&str], &str, &str)] = &[
    (
        &["task", "tasks", "todo", "todos", "to-do", "to-dos"],
        "gworkspace",
        "list_tasks",
    ),
    (
        &["inbox", "email", "emails", "gmail"],
        "gworkspace",
        "search_gmail_messages",
    ),
];

/// Words that ask for the current state of a topic, not its history.
/// #12830 review: `my`, `now` and `today` are not cues; they turn up in
/// drafts and recaps as often as in live-state questions.
pub const STATE_CUES: &[&str] = &[
    "open",
    "current",
    "currently",
    "pending",
    "due",
    "latest",
    "unread",
    "outstanding",
];

/// Words that mark a recap of the conversation or a writing request; with
/// one, a topic word and a state cue do not make a live-state question,
/// though naming the tool still does (#12830 review).
pub const NOT_LIVE_WORDS: &[&str] = &[
    "above",
    "earlier",
    "previously",
    "draft",
    "drafting",
    "write",
    "writing",
    "rewrite",
    "compose",
];

/// One tool call made during an ask turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallRecord {
    /// The registered tool name (`mcp__<server>__<tool>` for MCP tools).
    pub name: String,
    /// The MCP server, or [`BUILTIN_SERVER`].
    pub server: String,
    /// Whether the tool returned a success.
    pub ok: bool,
    /// The text the tool returned to the model.
    pub text: String,
}

/// The tool calls of one ask turn, in call order; shared with the wrappers.
#[derive(Debug, Clone, Default)]
pub struct ToolCalls(Arc<Mutex<Vec<ToolCallRecord>>>);

impl ToolCalls {
    /// Every call recorded so far.
    pub fn snapshot(&self) -> Vec<ToolCallRecord> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn push(&self, record: ToolCallRecord) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(record);
    }
}

/// What one ask turn read, for [`guard_answer`].
#[derive(Debug, Clone, Default)]
pub struct Turn {
    /// The connector tools the question asks to read ([`wanted_tools`]).
    pub wanted: Vec<String>,
    /// The subset of `wanted` registered for this ask.
    pub readable: Vec<String>,
    /// Every tool call of the turn, the corrective turn included.
    pub calls: Vec<ToolCallRecord>,
}

/// The server half of a registered tool name.
fn server_of(name: &str) -> &str {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.rsplit_once("__"))
        .map_or(BUILTIN_SERVER, |(server, _)| server)
}

/// The info line one tool call logs: name, server and outcome. It carries no
/// argument and no result text.
/// Test: `super::tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`.
pub fn tool_call_log_line(name: &str, server: &str, ok: bool) -> String {
    let result = if ok { "ok" } else { "error" };
    format!("ask: tool call name={name} server={server} result={result}")
}

/// A registered tool that logs and records each call, then returns the
/// inner tool's result unchanged.
struct LoggedTool {
    name: String,
    server: String,
    schema: Value,
    inner: Arc<ToolRegistry>,
    calls: ToolCalls,
}

#[async_trait]
impl ToolExecutor for LoggedTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let result = self.inner.dispatch(&self.name, args).await;
        let ok = matches!(result, ToolResult::Success { .. });
        tracing::info!("{}", tool_call_log_line(&self.name, &self.server, ok));
        self.calls.push(ToolCallRecord {
            name: self.name.clone(),
            server: self.server.clone(),
            ok,
            text: result.content().to_string(),
        });
        result
    }
}

/// `registry` with every tool wrapped to log and record its calls, the
/// shared call record, and the registered tool names.
///
/// What: the same names and schemas; each call goes through the original
/// tool. A schema without a function name cannot be dispatched by name and
/// is warned about and left out.
/// Test: `super::tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`.
pub fn logged(registry: ToolRegistry) -> (ToolRegistry, ToolCalls, Vec<String>) {
    let inner = Arc::new(registry);
    let calls = ToolCalls::default();
    let mut out = ToolRegistry::new();
    let mut names = Vec::new();
    for schema in inner.schemas() {
        let Some(name) = schema["function"]["name"].as_str().map(str::to_string) else {
            tracing::warn!(%schema, "ask: a tool schema has no function name; not registered");
            continue;
        };
        names.push(name.clone());
        out.register(Arc::new(LoggedTool {
            server: server_of(&name).to_string(),
            name,
            schema,
            inner: Arc::clone(&inner),
            calls: calls.clone(),
        }));
    }
    (out, calls, names)
}

/// Whether `name` is a [`LIVE_TOPICS`] connector tool.
fn is_live_tool(name: &str) -> bool {
    LIVE_TOPICS
        .iter()
        .any(|(_, server, tool)| composed_name(server, tool) == name)
}

/// The connector tools `question` asks to read, composed
/// (`mcp__<server>__<tool>`); empty for an ordinary question.
///
/// Why: #12830 — conservative, so an ordinary question never costs an extra
/// model turn.
/// What: a topic matches when the question names its tool (`list_tasks`),
/// always; or when it holds one of the topic's words and a [`STATE_CUES`]
/// word and no [`NOT_LIVE_WORDS`] word. #12830 review: by design, a
/// topic-and-cue question with a recap or drafting word ("which tasks are
/// open that I wrote earlier") is treated as not live; naming the tool makes
/// it live. Words are lower-cased runs of letters, digits, `_` and `-`. An empty
/// result means [`guard_answer`] never returns [`unread_reply`], whether or
/// not a connector is registered.
/// Test: `super::tests::live_state_unit_tests::only_a_live_state_question_wants_a_connector`.
pub fn wanted_tools(question: &str) -> Vec<String> {
    let lower = question.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .map(|w| w.trim_matches('-'))
        .filter(|w| !w.is_empty())
        .collect();
    // #12830 review: the recap/draft veto applies to the topic-and-cue route
    // only; a named tool always counts.
    let cued = words.iter().any(|w| STATE_CUES.contains(w))
        && !words.iter().any(|w| NOT_LIVE_WORDS.contains(w));
    let mut out: Vec<String> = Vec::new();
    for (topic, server, tool) in LIVE_TOPICS {
        let named = words.contains(tool);
        let asked = cued && words.iter().any(|w| topic.contains(w));
        let composed = composed_name(server, tool);
        if (named || asked) && !out.contains(&composed) {
            out.push(composed);
        }
    }
    out
}

/// The one corrective user turn, when `readable` connector tools exist and
/// `calls` holds no call to any of them; `None` otherwise.
/// Test: `super::tests::live_state_tests::a_live_task_question_after_replayed_turns_reads_the_connector`.
pub fn corrective_prompt(readable: &[String], calls: &[ToolCallRecord]) -> Option<String> {
    if readable.is_empty() || calls.iter().any(|c| readable.contains(&c.name)) {
        return None;
    }
    let tools = readable
        .iter()
        .map(|t| format!("`{t}`"))
        .collect::<Vec<_>>()
        .join(" or ");
    Some(format!(
        "You answered without reading live state. Earlier turns are history, not the current \
         state. Call {tools} now and answer only from what it returns. If the call fails, say so \
         and give no id or title from earlier turns."
    ))
}

/// The plain reply for a live-state question whose connector was not read.
///
/// What: names why — no connector registered, its call failed, or it was
/// not called — and gives no id or title.
/// Test: `super::tests::live_state_tests::an_unavailable_or_failing_connector_is_reported_plainly`.
pub fn unread_reply(turn: &Turn) -> String {
    let Some(tool) = turn.readable.first() else {
        return "I cannot read live state for this: no tool that reads it is available to me \
                in this ask, so I am not giving any id or title from earlier turns."
            .to_string();
    };
    let failed = turn
        .calls
        .iter()
        .any(|c| !c.ok && turn.readable.contains(&c.name));
    let why = if failed {
        format!("the call to `{tool}` failed in this turn")
    } else {
        format!("I made no call to `{tool}` in this turn")
    };
    format!(
        "I cannot read live state for this: {why}, so I am not giving any id or title from \
         earlier turns."
    )
}

/// A value the answer labels as an id: "ID is X", "id: X", "IDs X".
static ID_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\bids?\b(?:\s*(?:(?:is|was|are|of)\b|[:=#]))*\s*["'`“‘(]?([A-Za-z0-9][A-Za-z0-9_+/=.:-]*)"#,
    )
    .expect("static regex")
});

/// A quoted value the answer labels as a title: `title is "X"`.
static TITLE_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\btitle[sd]?\b[^"“`\n]{0,24}["“`]([^"”`\n]{1,200})["”`]"#)
        .expect("static regex")
});

/// An id-shaped token: letters first, then `-`/`_` segments (`t-731`).
static ID_SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b[A-Za-z][A-Za-z0-9]*(?:[-_][A-Za-z0-9]+)+").expect("static regex")
});

/// A letter-and-digit token opening a line or list item (`- P14 …`).
static LIST_HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^[ \t]*(?:(?:[-*+]|\d+[.)]|#{1,6})[ \t]+)?([A-Za-z][A-Za-z0-9]*[0-9][A-Za-z0-9]*)\b",
    )
    .expect("static regex")
});

/// An opaque token of 16 or more id characters (a base64 id).
static OPAQUE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/_=-]{16,}").expect("static regex"));

/// The byte ranges of fenced code blocks (```` ``` ```` or `~~~`) in `text`;
/// an unclosed fence runs to the end.
fn fenced(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut open: Option<usize> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let fence = line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~");
        match (fence, open) {
            (true, None) => open = Some(at),
            (true, Some(start)) => {
                out.push(start..at + line.len());
                open = None;
            }
            _ => {}
        }
        at += line.len();
    }
    if let Some(start) = open {
        out.push(start..text.len());
    }
    out
}

/// The spans of every id or title `answer` claims, sorted, without overlap,
/// outside fenced code.
///
/// What: labelled ids holding a digit ([`ID_CLAIM`]), quoted titles
/// ([`TITLE_CLAIM`]), id-shaped tokens with a digit ([`ID_SHAPE`]),
/// letter-and-digit tokens opening a line or list item ([`LIST_HEAD`]) and
/// opaque tokens holding a letter and a digit ([`OPAQUE`]). Where spans
/// overlap the earliest, then longest, wins.
/// Test: `super::tests::live_state_unit_tests::claims_are_found_at_their_spans_outside_code`.
pub fn claims(answer: &str) -> Vec<Range<usize>> {
    let has_digit = |s: &str| s.chars().any(|c| c.is_ascii_digit());
    let mut spans: Vec<Range<usize>> = Vec::new();
    for caps in ID_CLAIM.captures_iter(answer) {
        if let Some(m) = caps.get(1) {
            let value = m.as_str().trim_end_matches(['.', ':']);
            if has_digit(value) {
                spans.push(m.start()..m.start() + value.len());
            }
        }
    }
    for caps in TITLE_CLAIM.captures_iter(answer) {
        if let Some(m) = caps.get(1) {
            let lead = m.as_str().len() - m.as_str().trim_start().len();
            let value = m.as_str().trim();
            if !value.is_empty() {
                spans.push(m.start() + lead..m.start() + lead + value.len());
            }
        }
    }
    for m in ID_SHAPE.find_iter(answer).filter(|m| has_digit(m.as_str())) {
        spans.push(m.range());
    }
    for caps in LIST_HEAD.captures_iter(answer) {
        if let Some(m) = caps.get(1) {
            spans.push(m.range());
        }
    }
    for m in OPAQUE.find_iter(answer) {
        let token = m.as_str().trim_end_matches('=');
        if has_digit(token) && token.chars().any(|c| c.is_ascii_alphabetic()) {
            spans.push(m.range());
        }
    }
    let code = fenced(answer);
    spans.retain(|s| !code.iter().any(|c| c.start <= s.start && s.end <= c.end));
    spans.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    let mut out: Vec<Range<usize>> = Vec::new();
    for span in spans {
        if out.last().is_none_or(|last| span.start >= last.end) {
            out.push(span);
        }
    }
    out
}

/// Whether `value` appears in the lower-cased `evidence` as a whole token:
/// no letter, digit, `_` or `-` on either side, so `t-73` is not backed by
/// `t-731`.
/// Test: `super::tests::live_state_tests::a_prefix_of_a_returned_id_is_not_backed_by_it`.
pub fn backed(value: &str, evidence: &str) -> bool {
    let value = value.to_lowercase();
    if value.is_empty() {
        return true;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    evidence.match_indices(&value).any(|(i, _)| {
        let before = evidence[..i].chars().next_back();
        let after = evidence[i + value.len()..].chars().next();
        !before.is_some_and(word) && !after.is_some_and(word)
    })
}

/// Every string inside a JSON tool result, so an escaped title still matches.
fn json_strings(value: &Value, out: &mut String) {
    match value {
        Value::String(s) => {
            out.push_str(s);
            out.push('\n');
        }
        Value::Array(items) => items.iter().for_each(|v| json_strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| json_strings(v, out)),
        _ => {}
    }
}

/// The answer the ask returns and logs, settled against what `turn` read.
///
/// Why: #12830 — a live-state answer must come from this turn's connector
/// read, never from replayed turns or from nothing.
/// What: a live-state question ([`Turn::wanted`] not empty) with no
/// successful call to a wanted tool returns [`unread_reply`]. A turn with a
/// successful [`LIVE_TOPICS`] call replaces each [`claims`] span not
/// [`backed`] by those results, `question` or `instructions` with
/// [`UNVERIFIED`] and appends [`UNVERIFIED_NOTE`]. Any other turn's answer
/// is returned byte for byte.
/// Test: `super::tests::live_state_tests::every_task_id_in_the_answer_comes_from_this_turns_tool_result`,
/// `super::tests::live_state_tests::a_non_task_answer_is_left_byte_identical`,
/// `super::tests::live_state_tests::a_fenced_code_block_is_left_untouched`,
/// `super::tests::live_state_tests::an_unavailable_or_failing_connector_is_reported_plainly`.
pub fn guard_answer(answer: &str, turn: &Turn, question: &str, instructions: &str) -> String {
    if !turn.wanted.is_empty()
        && !turn
            .calls
            .iter()
            .any(|c| c.ok && turn.wanted.contains(&c.name))
    {
        tracing::warn!(
            tool_calls = turn.calls.len(),
            "ask: live-state question with no successful connector read; answer replaced",
        );
        return unread_reply(turn);
    }
    let mut evidence = format!("{question}\n{instructions}");
    let mut read = false;
    for call in turn.calls.iter().filter(|c| c.ok && is_live_tool(&c.name)) {
        read = true;
        evidence.push('\n');
        evidence.push_str(&call.text);
        evidence.push('\n');
        if let Ok(value) = serde_json::from_str::<Value>(&call.text) {
            json_strings(&value, &mut evidence);
        }
    }
    if !read {
        return answer.to_string();
    }
    let evidence = evidence.to_lowercase();
    let unbacked: Vec<Range<usize>> = claims(answer)
        .into_iter()
        .filter(|s| !backed(&answer[s.clone()], &evidence))
        .collect();
    if unbacked.is_empty() {
        return answer.to_string();
    }
    let mut out = String::with_capacity(answer.len() + UNVERIFIED_NOTE.len());
    let mut last = 0;
    for span in &unbacked {
        out.push_str(&answer[last..span.start]);
        out.push_str(UNVERIFIED);
        last = span.end;
    }
    out.push_str(&answer[last..]);
    tracing::warn!(
        replaced = unbacked.len(),
        tool_calls = turn.calls.len(),
        "ask: the answer named an id or title no connector returned this turn; marked unverified",
    );
    format!("{out}\n\n{UNVERIFIED_NOTE}")
}
