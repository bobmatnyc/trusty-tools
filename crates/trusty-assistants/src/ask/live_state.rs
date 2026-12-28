//! Tool-call logging, the engine read and the answer check for one ask
//! turn (#12830).
//!
//! Why: after replayed turns a model answered a live-state question (the
//! first open task) from the replayed history: a stale title, an invented id
//! and no tool call. A corrective turn asking it to call the tool did not
//! help a local model, so the engine now reads the connector itself.
//! What:
//! - [`logged`] wraps every registered tool so each call is logged as
//!   [`tool_call_log_line`] and its result kept for the turn ([`ToolCalls`]).
//! - [`read_named`] is the engine read: when the question names a registered
//!   [`ENGINE_READS`] tool that takes no required argument (today only
//!   `list_tasks`), the engine calls it with `{}` before the model runs and
//!   appends the call and its result to the transcript after the question.
//!   A named tool that is not registered, or a read that fails, ends the ask
//!   with [`unavailable_reply`] or [`failed_reply`] and no model request.
//!   #12850: a natural live-state task question that names no tool
//!   ([`super::live_question`], whose doc holds the trigger table) reads
//!   [`TASK_READ`] the same way when it is registered.
//! - [`guard_answer`] settles the answer on a turn that read a
//!   [`LIVE_TOOLS`] connector: after an engine read, an answer holding no
//!   value the read returned is replaced by [`render_read`]; otherwise each
//!   id or title the answer claims that the read, the question and the
//!   instructions do not contain is replaced at its own span by
//!   [`UNVERIFIED`], outside fenced code ([`claims`]).
//!
//! A question that neither names `list_tasks` nor is a live task question
//! (a recap, a draft, a write, advice) triggers no engine read and no reply
//! swap: the model answers as it chooses, and its ids and titles are checked
//! only when it called a connector itself in that turn.
//!
//! Evidence is only the live connectors' successful results, the question and
//! the instructions. Replayed turns, the recall block and `okg_search` results
//! are history, not live state, so an id they hold is marked unverified.
//! Logs carry tool names and outcomes only, plus the gworkspace account name a
//! call ran as (#13138), never arguments or result text. #13773: the one
//! exception is a [`DETAIL_LOGGED_TOOLS`] tool, whose arguments are only
//! validated times: [`tool_call_detail_line`] adds its arguments (on success)
//! and its result.
//! Test: `super::tests::live_state_tests`, `super::tests::live_state_unit_tests`.

use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use trusty_code::agent_loop::Transcript;
use trusty_code::llm::{FunctionCall, ToolCall};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::owner_turns::owner_question;
use super::source_labels::names_live_source;
use super::time_overlap::TIME_OVERLAP_TOOL_NAME;

/// The server logged for a tool the ask engine provides itself.
pub const BUILTIN_SERVER: &str = "ta";

/// What replaces an id or title no live connector returned this turn.
pub const UNVERIFIED: &str = "[unverified]";

/// Appended to an answer that had a value replaced by [`UNVERIFIED`].
pub const UNVERIFIED_NOTE: &str = "I cannot read live state for the items marked [unverified]: \
     no tool call in this turn returned them, so they may be stale or wrong.";

/// Connector tools (server, tool) whose successful results are live-state
/// evidence for [`guard_answer`].
pub const LIVE_TOOLS: &[(&str, &str)] = &[
    ("gworkspace", "list_tasks"),
    ("gworkspace", "search_gmail_messages"),
];

/// Connector tools (server, tool) the engine reads itself when the question
/// names one; each must take no required argument. Explicit and narrow.
pub const ENGINE_READS: &[(&str, &str)] = &[("gworkspace", "list_tasks")];

/// The task connector a natural live-state question reads (#12850).
pub const TASK_READ: (&str, &str) = ("gworkspace", "list_tasks");

/// The most characters of an engine read [`render_read`] quotes.
pub const READ_RENDER_CAP: usize = 1500;

/// The tool call id the engine read carries in the transcript.
const ENGINE_READ_CALL_ID: &str = "engine-read-1";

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

/// What the model was sent of a turn's attached files (#14330).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileRead {
    /// The text files, one after the other; empty for images alone.
    pub text: String,
    /// Whether an image was sent: what it shows cannot be compared.
    pub image: bool,
    /// How many files were sent.
    pub files: usize,
}

/// What one ask turn read, for [`guard_answer`].
#[derive(Debug, Clone, Default)]
pub struct Turn {
    /// The tool the engine read before the model ran, if any. #13309: a
    /// failed read is named too; its record has `ok == false` and the turn
    /// ends with [`failed_reply`].
    pub engine_read: Option<String>,
    /// Every tool call of the turn, the engine read included.
    pub calls: Vec<ToolCallRecord>,
    /// Whether the turn's registry offered a `slack-mcp` tool (#13526): with
    /// none offered and none called, the no-Slack line is not shown.
    pub slack_offered: bool,
    /// #14330: the attached files the model was sent this turn, if any: a
    /// source for claims about those files and for nothing else.
    pub file: Option<FileRead>,
}

/// The server half of a registered tool name.
fn server_of(name: &str) -> &str {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.rsplit_once("__"))
        .map_or(BUILTIN_SERVER, |(server, _)| server)
}

/// The info line one tool call logs: name, server, outcome and, for a call
/// that ran as a scoped gworkspace account, `account=<name>` (#13138). It
/// carries no argument and no result text.
/// Test: `super::tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`.
pub fn tool_call_log_line(name: &str, server: &str, ok: bool, account: Option<&str>) -> String {
    let result = if ok { "ok" } else { "error" };
    let line = format!("ask: tool call name={name} server={server} result={result}");
    match account {
        Some(account) => format!("{line} account={account}"),
        None => line,
    }
}

/// Tools whose call logs a second line with its arguments and result.
///
/// Why: #13773 — an installed check must show that minutes came from code,
/// and the name-and-outcome line cannot. What: only tools whose arguments
/// and results hold no message body, title or secret: `time_overlap` takes
/// times alone, refuses any other key before it runs, and its errors echo
/// neither a typed value nor a non-identifier key.
pub const DETAIL_LOGGED_TOOLS: &[&str] = &[TIME_OVERLAP_TOOL_NAME];

/// The detail line for a [`DETAIL_LOGGED_TOOLS`] call, else `None`. The
/// arguments are logged only when the call succeeded, so a refused call's
/// unvalidated text is never logged; newlines are flattened to one line.
/// Test: `super::tests::live_state_tests::a_time_overlap_call_logs_its_arguments_and_result`,
/// `super::tests::live_state_unit_tests::only_a_detail_logged_tool_gets_a_detail_line`.
pub fn tool_call_detail_line(name: &str, args: &Value, ok: bool, result: &str) -> Option<String> {
    if !DETAIL_LOGGED_TOOLS.contains(&name) {
        return None;
    }
    let result = result.replace(['\n', '\r'], " ");
    Some(if ok {
        format!("ask: tool call detail name={name} args={args} result={result}")
    } else {
        format!("ask: tool call detail name={name} result={result}")
    })
}

tokio::task_local! {
    /// #13138: the account the tool call in this scope ran as, set by
    /// [`note_call_account`] inside one [`LoggedTool`] call.
    static CALL_ACCOUNT: std::cell::RefCell<Option<String>>;
}

/// Record that the tool call now running runs as gworkspace `account` (the
/// profile name, after scoping), for its [`tool_call_log_line`]. Outside a
/// [`LoggedTool`] call it does nothing.
/// Test: `super::tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`.
pub fn note_call_account(account: &str) {
    // #13138: no logged call in scope (a direct dispatch) has no line to mark.
    let _ = CALL_ACCOUNT.try_with(|slot| *slot.borrow_mut() = Some(account.to_string()));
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
        // #13773: kept only for a detail-logged tool; no other call clones its args.
        let detail_args = DETAIL_LOGGED_TOOLS
            .contains(&self.name.as_str())
            .then(|| args.clone());
        // #13138: the scoped account the call ran as, noted inside the dispatch.
        let call = CALL_ACCOUNT.scope(std::cell::RefCell::new(None), async {
            let result = self.inner.dispatch(&self.name, args).await;
            let account = CALL_ACCOUNT.try_with(|slot| slot.borrow_mut().take());
            (result, account.ok().flatten())
        });
        // #13419: each call is one timed step of the ask.
        let step = format!("tool:{}", self.name);
        // #14098: and one live tool step: its safe name and ms, never args or result.
        let live = super::daemon::activity::open(
            super::daemon::activity::StepKind::Tool,
            Some(&self.name),
        );
        let (result, account) = super::step_timing::timed(&step, call).await;
        let ok = matches!(result, ToolResult::Success { .. });
        if let Some(live) = live {
            live.finish(ok);
        }
        let line = tool_call_log_line(&self.name, &self.server, ok, account.as_deref());
        tracing::info!("{line}");
        // #13773: the wider tool log, for the detail-logged tools only.
        if let Some(args) = detail_args
            && let Some(detail) = tool_call_detail_line(&self.name, &args, ok, result.content())
        {
            tracing::info!("{detail}");
        }
        self.calls.push(ToolCallRecord {
            name: self.name.clone(),
            server: self.server.clone(),
            ok,
            text: result.content().to_string(),
        });
        result
    }
}

/// `registry` with every tool wrapped to log and record its calls, and the
/// shared call record.
///
/// What: the same names and schemas; each call goes through the original
/// tool. A schema without a function name cannot be dispatched by name and
/// is warned about and left out.
/// Test: `super::tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`.
pub fn logged(registry: ToolRegistry) -> (ToolRegistry, ToolCalls) {
    let calls = ToolCalls::default();
    (logged_into(registry, calls.clone()), calls)
}

/// [`logged`] recording into `calls`, a record a tool of the turn already
/// holds (#12832 crit 7: `save_markdown` checks what this ask read).
/// Test: `super::tests::save_markdown_tests::inline_content_for_a_known_document_is_refused`.
pub fn logged_into(registry: ToolRegistry, calls: ToolCalls) -> ToolRegistry {
    let inner = Arc::new(registry);
    let mut out = ToolRegistry::new();
    for schema in inner.schemas() {
        let Some(name) = schema["function"]["name"].as_str().map(str::to_string) else {
            tracing::warn!(%schema, "ask: a tool schema has no function name; not registered");
            continue;
        };
        out.register(Arc::new(LoggedTool {
            server: server_of(&name).to_string(),
            name,
            schema,
            inner: Arc::clone(&inner),
            calls: calls.clone(),
        }));
    }
    out
}

/// Whether `name` is a [`LIVE_TOOLS`] connector tool.
fn is_live_tool(name: &str) -> bool {
    LIVE_TOOLS
        .iter()
        .any(|(server, tool)| composed_name(server, tool) == name)
}

/// The [`ENGINE_READS`] tool `question` names, composed
/// (`mcp__<server>__<tool>`); `None` when it names none.
///
/// What: a tool is named when its bare name (`list_tasks`) is one of the
/// question's words: lower-cased runs of letters, digits, `_` and `-`.
/// Test: `super::tests::live_state_unit_tests::only_a_question_naming_the_tool_is_an_engine_read`.
pub fn named_read(question: &str) -> Option<String> {
    let lower = question.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
        .filter(|w| !w.is_empty())
        .collect();
    ENGINE_READS
        .iter()
        .find(|(_, tool)| words.contains(tool))
        .map(|(server, tool)| composed_name(server, tool))
}

/// The tool `question` makes the engine read, and whether the question
/// named it: a named [`ENGINE_READS`] tool first, else [`TASK_READ`] for a
/// natural live task question (#12850).
///
/// Why: the chat server adds text to every question ("end your reply with
/// …"), and its words must neither block nor start a read.
/// What: decides on [`super::owner_turns::owner_question`], which takes off
/// only the server's exact text, once, at the very end. Any other text counts
/// as the user's, a look-alike included.
/// Test: `super::tests::live_state_unit_tests::natural_task_questions_follow_the_trigger_table`,
/// `super::tests::live_state_unit_tests::the_text_the_chat_server_adds_never_changes_the_engine_read`,
/// `super::tests::live_state_unit_tests::text_that_looks_like_the_servers_addition_does_not_lift_the_veto`.
pub fn engine_read_for(question: &str) -> Option<(String, bool)> {
    // #12850: the user's own words decide, not the chat server's.
    let question = super::owner_turns::owner_question(question);
    if let Some(tool) = named_read(question) {
        return Some((tool, true));
    }
    super::live_question::is_live_task_question(question)
        .then(|| (composed_name(TASK_READ.0, TASK_READ.1), false))
}

/// What [`read_named`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// The question asks for no engine read, or asks naturally for a
    /// connector that is not usable; the ask runs as before.
    NotNamed,
    /// The named tool is not registered, or takes a required argument.
    Unavailable,
    /// The named tool's call failed.
    Failed(String),
    /// The named tool was read; its call and result are in the transcript.
    Done(String),
}

/// Whether the registered `schema` lists a required argument.
fn has_required_args(schema: &Value) -> bool {
    schema["function"]["parameters"]["required"]
        .as_array()
        .is_some_and(|r| !r.is_empty())
}

/// The engine read: call the tool `question` names before the model runs.
///
/// Why: #12830 — after replayed turns a model ignored both the tool and a
/// corrective turn naming it; a read the engine makes needs no compliance.
/// What: [`engine_read_for`] picks the tool. Named, but not registered or
/// with a required argument: [`Read::Unavailable`]. #12850: picked by a
/// natural question and not usable: [`Read::NotNamed`], so an instance
/// without the task connector answers as before. Otherwise it is
/// dispatched with `{}` through `registry` (the [`logged`] one, so the call
/// is logged and
/// recorded), `ask: engine read tool=<name> result=ok|error|timeout` is
/// logged, and on success an assistant tool call plus its result are
/// appended to `transcript` after the question. #12830 review: the read runs
/// before the agent loop, so its timeout does not cover it; `bound` (the
/// ask's `timeout_secs`) does, and a read past it is [`Read::Failed`].
/// Test: `super::tests::live_state_tests::the_engine_reads_a_named_tool_before_a_model_that_never_calls_it`,
/// `super::tests::live_state_tests::a_hung_engine_read_is_bounded_by_the_ask_timeout`,
/// `super::tests::live_state_tests::an_unavailable_or_failing_connector_is_reported_plainly`,
/// `super::tests::live_state_tests::a_natural_live_state_question_triggers_one_engine_read`,
/// `super::tests::live_state_tests::recap_and_draft_questions_read_no_task_connector`.
pub async fn read_named(
    question: &str,
    registry: &ToolRegistry,
    transcript: &mut Transcript,
    bound: std::time::Duration,
) -> Read {
    let Some((tool, named)) = engine_read_for(question) else {
        return Read::NotNamed;
    };
    let usable = registry
        .schema_for(&tool)
        .is_some_and(|s| !has_required_args(&s));
    // #12850: a natural question never ends the ask for a missing connector.
    if !usable && !named {
        return Read::NotNamed;
    }
    if !usable {
        tracing::info!(tool = %tool, "ask: engine read tool not available");
        return Read::Unavailable;
    }
    // #12830 review: a hung `tools/call` must not hang the ask.
    let dispatch = registry.dispatch(&tool, Value::Object(Default::default()));
    let Ok(result) = tokio::time::timeout(bound, dispatch).await else {
        tracing::warn!("ask: engine read tool={tool} result=timeout");
        return Read::Failed(tool);
    };
    let ok = matches!(result, ToolResult::Success { .. });
    tracing::info!(
        "ask: engine read tool={tool} result={}",
        if ok { "ok" } else { "error" }
    );
    if !ok {
        return Read::Failed(tool);
    }
    let call = ToolCall {
        id: ENGINE_READ_CALL_ID.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: tool.clone(),
            arguments: "{}".into(),
        },
    };
    transcript.push_assistant(None, std::slice::from_ref(&call));
    transcript.push_tool_result(ENGINE_READ_CALL_ID, &tool, result.content());
    Read::Done(tool)
}

/// The reply when the question names a connector tool that is not available.
/// Test: `super::tests::live_state_tests::an_unavailable_or_failing_connector_is_reported_plainly`.
pub fn unavailable_reply() -> String {
    "I cannot read live state for this: no tool that reads it is available to me in this \
     ask, so I am not giving any id or title from earlier turns."
        .to_string()
}

/// The reply when the engine read of `tool` failed (criterion 6).
/// Test: `super::tests::live_state_tests::an_unavailable_or_failing_connector_is_reported_plainly`.
pub fn failed_reply(tool: &str) -> String {
    format!(
        "I cannot read live state for this: the call to `{tool}` failed in this turn, so I \
         am not giving any id or title from earlier turns."
    )
}

/// The capped quote of an engine read that replaces an answer ignoring it.
/// Test: `super::tests::live_state_unit_tests::a_rendered_read_is_capped`.
pub fn render_read(tool: &str, text: &str) -> String {
    let bare = tool.rsplit("__").next().unwrap_or(tool);
    let mut quoted: String = text.chars().take(READ_RENDER_CAP).collect();
    if text.chars().count() > READ_RENDER_CAP {
        quoted.push('…');
    }
    format!("`{bare}` returned just now:\n\n{quoted}")
}

/// The values a read returned: its JSON string leaves, or its non-empty
/// lines when it is not JSON; values `given` already holds are left out.
fn read_values(text: &str, given: &str) -> Vec<String> {
    let mut leaves = String::new();
    match serde_json::from_str::<Value>(text) {
        Ok(value) => json_strings(&value, &mut leaves),
        Err(_) => leaves.push_str(text),
    }
    leaves
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| l.chars().count() >= 3 && !backed(l, given))
        .collect()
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
/// an unclosed fence runs to the end. #12831: also skipped by `cited_sources`.
pub(crate) fn fenced(text: &str) -> Vec<Range<usize>> {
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
/// What: a turn with no successful [`LIVE_TOOLS`] call returns `answer`
/// byte for byte. After an engine read ([`Turn::engine_read`]), an answer
/// that holds none of the read's values ([`backed`], whole token) is
/// replaced by [`render_read`] alone, its closing thread-name line dropped
/// with it (#12850). Otherwise each [`claims`] span not backed by
/// the live results, `question` or `instructions` becomes [`UNVERIFIED`] and
/// [`UNVERIFIED_NOTE`] is appended; with none, `answer` is returned as is.
/// #14330: a delivered text file backs the ids and titles it holds; with a
/// delivered image none is marked, unless question or answer names a live source.
/// Test: `super::tests::live_state_tests::the_engine_reads_a_named_tool_before_a_model_that_never_calls_it`,
/// `super::tests::live_state_tests::a_compliant_answer_after_the_engine_read_is_kept_byte_for_byte`,
/// `super::tests::live_state_tests::every_task_id_in_the_answer_comes_from_this_turns_tool_result`,
/// `super::tests::live_state_tests::a_non_task_answer_is_left_byte_identical`,
/// `super::tests::live_state_tests::a_fenced_code_block_is_left_untouched`,
/// `super::tests::live_state_unit_tests::a_replaced_answer_leaves_nothing_behind_its_name_line_included`.
pub fn guard_answer(answer: &str, turn: &Turn, question: &str, instructions: &str) -> String {
    let given = format!("{question}\n{instructions}").to_lowercase();
    let mut evidence = given.clone();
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
    let lower = answer.to_lowercase();
    if let Some(tool) = &turn.engine_read
        && let Some(call) = turn.calls.iter().find(|c| c.ok && &c.name == tool)
        && !read_values(&call.text, &given)
            .iter()
            .any(|v| backed(v, &lower))
    {
        tracing::warn!(tool = %tool, "ask: the answer used nothing the engine read returned; read rendered");
        // #12850: the read alone; a thread-name line can repeat the stale answer.
        return render_read(tool, &call.text);
    }
    // #14330: an id or title in a delivered text file is that file's; one on
    // an image cannot be checked, unless the turn is about a live source.
    if let Some(file) = &turn.file {
        let live = names_live_source(owner_question(question)) || names_live_source(answer);
        if file.image && !live {
            return answer.to_string();
        }
        evidence.push_str(&file.text);
        evidence.push('\n');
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
    // #13237: before a closing thread-name line.
    super::writing::with_note(&out, UNVERIFIED_NOTE)
}
