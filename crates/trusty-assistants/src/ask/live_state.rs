//! Tool-call logging and the live-state check for one ask turn (#12830).
//!
//! Why: after replayed turns a model answered a live-state question (the
//! first open task) from the replayed history: a stale title, an invented id
//! and no tool call. The ask path logged no tool call, so a run could not
//! show whether a tool was used.
//! What: [`logged`] wraps every registered tool so each call is logged as
//! [`tool_call_log_line`] and its result is kept for the turn
//! ([`ToolCalls`]). [`guard_answer`] then replaces each id or title the
//! answer labels as one ("ID is …", "title is \"…\"") that neither this
//! turn's successful tool results nor the given text (question,
//! instructions) contain, and appends [`UNVERIFIED_NOTE`]. Replayed answers
//! are not evidence: they are what went stale.
//! Test: `super::tests::live_state_tests` — the whole module.

use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

/// The server logged for a tool the ask engine provides itself.
pub const BUILTIN_SERVER: &str = "ta";

/// What replaces an id or title no tool returned this turn.
pub const UNVERIFIED: &str = "[unverified]";

/// Appended to an answer that had a value replaced by [`UNVERIFIED`].
pub const UNVERIFIED_NOTE: &str = "I cannot read live state for the items marked [unverified]: \
     no tool call in this turn returned them, so they may be stale or wrong.";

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
            server: self.server.to_string(),
            ok,
            text: result.content().to_string(),
        });
        result
    }
}

/// `registry` with every tool wrapped to log and record its calls.
///
/// What: the same names and schemas; each call goes through the original
/// tool. A schema without a function name cannot be dispatched by name and
/// is warned about and left out.
/// Test: `super::tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`.
pub fn logged(registry: ToolRegistry) -> (ToolRegistry, ToolCalls) {
    let inner = Arc::new(registry);
    let calls = ToolCalls::default();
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
    (out, calls)
}

/// A value the answer labels as an id: "ID is X", "id: X", "IDs X". Only a
/// value holding a digit counts, so "ID is unknown" is no claim.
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

/// The ids and titles `answer` labels as such, in order, without repeats.
/// Test: `super::tests::live_state_tests::only_labelled_ids_and_titles_are_claims`.
pub fn claims(answer: &str) -> Vec<String> {
    let ids = ID_CLAIM
        .captures_iter(answer)
        .filter_map(|c| c.get(1))
        .map(|m| m.as_str().trim_end_matches(['.', ':']))
        .filter(|v| v.chars().any(|c| c.is_ascii_digit()));
    let titles = TITLE_CLAIM
        .captures_iter(answer)
        .filter_map(|c| c.get(1))
        .map(|m| m.as_str().trim());
    let mut out: Vec<String> = Vec::new();
    for value in ids.chain(titles) {
        if !value.is_empty() && !out.iter().any(|v| v == value) {
            out.push(value.to_string());
        }
    }
    out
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

/// `answer` with every claimed id or title that no successful call in
/// `calls` and no text in `given` contains replaced by [`UNVERIFIED`], and
/// [`UNVERIFIED_NOTE`] appended; unchanged when every claim is backed.
///
/// Why: #12830 — a live-state answer must come from this turn's tool
/// results, never from replayed turns or from nothing.
/// What: [`claims`] finds the labelled values; each is backed when, case
/// folded, it appears in a successful call's text or in that text's JSON
/// strings, or in `given`. Matching is substring, so a claim never fails on
/// surrounding JSON.
/// Test: `super::tests::live_state_tests::a_live_task_answer_from_replayed_turns_says_it_cannot_read_live_state`,
/// `super::tests::live_state_tests::every_task_id_in_the_answer_comes_from_this_turns_tool_result`,
/// `super::tests::live_state_tests::only_labelled_ids_and_titles_are_claims`.
pub fn guard_answer(answer: &str, calls: &[ToolCallRecord], given: &[&str]) -> String {
    let mut evidence = given.join("\n");
    for call in calls.iter().filter(|c| c.ok) {
        evidence.push('\n');
        evidence.push_str(&call.text);
        evidence.push('\n');
        if let Ok(value) = serde_json::from_str::<Value>(&call.text) {
            json_strings(&value, &mut evidence);
        }
    }
    let evidence = evidence.to_lowercase();
    let mut unbacked: Vec<String> = claims(answer)
        .into_iter()
        .filter(|v| !evidence.contains(&v.to_lowercase()))
        .collect();
    if unbacked.is_empty() {
        return answer.to_string();
    }
    // A longer value first, so a shorter one inside it never splits it.
    unbacked.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let mut out = answer.to_string();
    for value in &unbacked {
        out = out.replace(value.as_str(), UNVERIFIED);
    }
    tracing::warn!(
        replaced = unbacked.len(),
        tool_calls = calls.len(),
        "ask: the answer named an id or title no tool returned this turn; marked unverified",
    );
    format!("{out}\n\n{UNVERIFIED_NOTE}")
}
