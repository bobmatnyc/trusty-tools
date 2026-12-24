//! [`RequestLogLlmClient`] — the `TCODE_MOCK_RECORD` request log around any
//! `TCODE_MOCK_LLM` client (#14140). Split out of `task::mock_llm`
//! (`#[path = "mock_llm_requests.rs"] mod mock_llm_requests;`) for the
//! 500-SLOC cap; `use super::*` pulls in the parent's types.
//!
//! Why: a scripted mock ignores its request, so a mock rehearsal could not
//! show what the model would have been sent: a steer from `session.send`, a
//! tool result, the coder's prompt.
//! What: [`build_llm_client`] wraps the mock it selects in this decorator
//! when [`MOCK_RECORD_ENV`] names a file. Each `chat` or `chat_stream` call
//! appends one JSON line, then forwards unchanged:
//! `{"call":n,"agent":"pm"|"coder"|"unknown","model":..,"tools":[..],
//! "messages":[{"role":..,"content":..,"tool_call_id":..,"tool_calls":[..]}]}`.
//! `call` counts from 0 on this client (one client per `task.run`). `agent`
//! is read from the request's tools: `delegate_to_agent` offered is the PM,
//! `bash` alone is the micro coder. A write error is logged at `warn` and
//! never fails the call. With the variable unset or empty there is no
//! wrapper and nothing is written. Only mock clients are wrapped, so a live
//! model's prompts never reach the file.
//! Test: `task::mock_llm::mock_llm_requests::tests::*`,
//! `task::micro_delegate_tests::echo_edit_edits_the_tree_and_records_the_steer`.

use std::io::Write as _;
use std::path::PathBuf;

use super::*;
use crate::llm::ChatStream;

/// Environment variable naming the file each mock request is appended to.
pub const MOCK_RECORD_ENV: &str = "TCODE_MOCK_RECORD";

/// Appends one line per request to a file, then forwards to `inner`.
///
/// Why/What: see the module docs.
/// Test: `task::mock_llm::mock_llm_requests::tests::each_call_appends_one_line_with_the_messages`.
pub struct RequestLogLlmClient {
    inner: Arc<dyn InferenceAdapter>,
    path: PathBuf,
    calls: AtomicUsize,
}

/// `inner` wrapped in a [`RequestLogLlmClient`] appending to `path`, or
/// `inner` unchanged when `path` is `None`.
///
/// Test: `task::mock_llm::mock_llm_requests::tests::unset_record_env_builds_no_wrapper_and_writes_nothing`.
pub fn wrap_with_request_log(
    inner: Arc<dyn InferenceAdapter>,
    path: Option<PathBuf>,
) -> Arc<dyn InferenceAdapter> {
    match path {
        Some(path) => Arc::new(RequestLogLlmClient {
            inner,
            path,
            calls: AtomicUsize::new(0),
        }),
        None => inner,
    }
}

/// The path in [`MOCK_RECORD_ENV`], `None` when unset or empty.
pub fn request_log_path_from_env() -> Option<PathBuf> {
    std::env::var_os(MOCK_RECORD_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

impl RequestLogLlmClient {
    /// Append `req`'s line; log and go on when the write fails.
    fn record(&self, req: &ChatRequest) {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut line = request_line(call, req).to_string();
        line.push('\n');
        // One write per line, so concurrent calls never interleave a line.
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if let Err(e) = written {
            tracing::warn!(
                path = %self.path.display(),
                call,
                "{MOCK_RECORD_ENV}: request not recorded: {e}"
            );
        }
    }
}

/// The agent a request is for, read from the tools it offers.
fn agent_of(tools: &[&str]) -> &'static str {
    if tools.contains(&"delegate_to_agent") {
        "pm"
    } else if tools == ["bash"] {
        "coder"
    } else {
        "unknown"
    }
}

/// The record for one request: number, agent, model, tools and messages.
fn request_line(call: usize, req: &ChatRequest) -> Value {
    let tools: Vec<&str> = req
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.as_str())
        .collect();
    let messages: Vec<Value> = req
        .messages
        .iter()
        .map(|m| {
            let calls: Option<Vec<&str>> = m
                .tool_calls
                .as_ref()
                .map(|calls| calls.iter().map(|c| c.function.name.as_str()).collect());
            json!({
                "role": m.role,
                "content": m.content,
                "tool_call_id": m.tool_call_id,
                "tool_calls": calls,
            })
        })
        .collect();
    json!({
        "call": call,
        "agent": agent_of(&tools),
        "model": req.model,
        "tools": tools,
        "messages": messages,
    })
}

#[async_trait]
impl InferenceAdapter for RequestLogLlmClient {
    crate::llm::delegating_adapter_identity!(inner);

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.record(req);
        self.inner.chat(req).await
    }

    async fn chat_stream(&self, req: &ChatRequest) -> Result<ChatStream, InferenceError> {
        self.record(req);
        self.inner.chat_stream(req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{ChatMessage, FunctionDefinition, ToolDefinition};

    fn request(tools: &[&str], messages: Vec<ChatMessage>) -> ChatRequest {
        let tools = tools
            .iter()
            .map(|name| {
                ToolDefinition::function(FunctionDefinition {
                    name: (*name).to_string(),
                    description: None,
                    parameters: None,
                    cache_control: None,
                })
            })
            .collect();
        ChatRequest {
            model: "bedrock/mock".to_string(),
            messages,
            temperature: None,
            max_tokens: None,
            tools: Some(tools),
            tool_choice: None,
            usage: None,
            response_schema: None,
            stop: None,
        }
    }

    fn lines(path: &std::path::Path) -> Vec<Value> {
        let text = std::fs::read_to_string(path).expect("log written");
        text.lines()
            .map(|l| serde_json::from_str(l).expect("each line is JSON"))
            .collect()
    }

    /// #14140: one line per `chat` and `chat_stream` call, with its number,
    /// agent, model and every message's role and text; the answer is the
    /// wrapped mock's.
    #[tokio::test]
    async fn each_call_appends_one_line_with_the_messages() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let log = tmp.path().join("mock-requests.jsonl");
        let client = wrap_with_request_log(Arc::new(EchoLlmClient::new()), Some(log.clone()));
        assert_eq!(client.name(), "mock-echo", "the wrapper keeps the identity");

        let pm = request(
            &["delegate_to_agent", "read_file"],
            vec![ChatMessage::system("sys"), ChatMessage::user("do it")],
        );
        let first = client.chat(&pm).await.expect("turn 0");
        assert_eq!(
            first.first_tool_calls()[0].function.name,
            "delegate_to_agent"
        );
        let tool_result =
            ChatMessage::tool_result("call-delegate", "delegate_to_agent", "coder said done");
        let coder = request(&["bash"], vec![ChatMessage::user("x"), tool_result]);
        let _stream = client.chat_stream(&coder).await.expect("turn 1 stream");

        let got = lines(&log);
        assert_eq!(got.len(), 2, "one line per call");
        assert_eq!(got[0]["call"], 0);
        assert_eq!(got[0]["agent"], "pm");
        assert_eq!(got[0]["model"], "bedrock/mock");
        assert_eq!(got[0]["messages"][1]["role"], "user");
        assert_eq!(got[0]["messages"][1]["content"], "do it");
        assert_eq!(got[1]["call"], 1);
        assert_eq!(got[1]["agent"], "coder");
        assert_eq!(got[1]["messages"][1]["role"], "tool");
        assert_eq!(got[1]["messages"][1]["content"], "coder said done");
        assert_eq!(got[1]["messages"][1]["tool_call_id"], "call-delegate");
    }

    /// #14140: a file that cannot be written is logged and the call still
    /// answers.
    #[tokio::test]
    async fn a_write_error_never_fails_the_call() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let log = tmp.path().join("no-such-dir").join("mock-requests.jsonl");
        let client = wrap_with_request_log(Arc::new(EchoLlmClient::new()), Some(log.clone()));
        client
            .chat(&request(&[], vec![]))
            .await
            .expect("the call answers");
        assert!(!log.exists());
    }

    /// #14140: with `TCODE_MOCK_RECORD` unset the built mock is unwrapped and
    /// a run writes nothing; set, the same mock writes one line per call.
    #[tokio::test]
    async fn unset_record_env_builds_no_wrapper_and_writes_nothing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let log = tmp.path().join("mock-requests.jsonl");
        let guard = MOCK_LLM_ENV_LOCK.lock().await;
        // SAFETY: test-only env mutation; serialized by `MOCK_LLM_ENV_LOCK`.
        unsafe {
            std::env::set_var(MOCK_LLM_ENV, MOCK_LLM_ECHO);
            std::env::remove_var(MOCK_RECORD_ENV);
        }
        let unset = build_llm_client();
        unsafe { std::env::set_var(MOCK_RECORD_ENV, &log) };
        let set = build_llm_client();
        unsafe {
            std::env::remove_var(MOCK_RECORD_ENV);
            std::env::remove_var(MOCK_LLM_ENV);
        }
        drop(guard);

        let unset = unset.expect("echo builds");
        unset.chat(&request(&[], vec![])).await.expect("answers");
        assert!(!log.exists(), "nothing is written with the variable unset");
        let set = set.expect("echo builds");
        set.chat(&request(&[], vec![])).await.expect("answers");
        assert_eq!(lines(&log).len(), 1);
    }
}
