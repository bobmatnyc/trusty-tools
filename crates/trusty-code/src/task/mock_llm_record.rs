//! [`RecordingEchoLlmClient`] — the `InferenceAdapter` behind
//! `TCODE_MOCK_LLM=record` (#12655). Split out of `task::mock_llm`
//! (`#[path = "mock_llm_record.rs"] mod mock_llm_record;`) to keep that file
//! under the 500-SLOC cap; `use super::*` pulls in the parent's types.
//!
//! Why: #12655's live check must see WHEN each model request is made and
//! WHICH tools it lists — the echo mock ignores its request, so a sandboxed
//! `ta ask` could not show that the first ask after a cold daemon start lists
//! every MCP server's tools without waiting on them.
//! What: per request, appends one JSON line to the file named by
//! [`MOCK_LLM_RECORD_LOG_ENV`], then answers exactly as [`EchoLlmClient`].
//! The line is `{"ts_ms":<epoch ms>,"call":<n>,"tools":["<name>",...]}`:
//! `call` counts requests on this client from 0 (one client per ask in the
//! `ta` daemon, so `call` 0 is an ask's first request) and `tools` lists the
//! request's tool names in order. No log path is an error on every request,
//! never a silent skip.
//! Test: `tests::a_request_appends_one_line_with_its_tool_names`,
//! `tests::no_log_path_fails_the_request`.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

/// The `TCODE_MOCK_LLM` value that selects [`RecordingEchoLlmClient`].
pub const MOCK_LLM_RECORD: &str = "record";

/// Environment variable naming the file [`RecordingEchoLlmClient`] appends
/// one line per model request to.
pub const MOCK_LLM_RECORD_LOG_ENV: &str = "TCODE_MOCK_LLM_RECORD_LOG";

/// Echo answers plus a per-request record of time and tool names (#12655).
///
/// Why/What: see the module docs.
/// Test: `tests::a_request_appends_one_line_with_its_tool_names`.
pub struct RecordingEchoLlmClient {
    echo: EchoLlmClient,
    log: Option<PathBuf>,
    calls: AtomicUsize,
}

impl RecordingEchoLlmClient {
    /// A client appending to `log`; `None` fails every request.
    pub fn new(log: Option<PathBuf>) -> Self {
        Self {
            echo: EchoLlmClient::new(),
            log,
            calls: AtomicUsize::new(0),
        }
    }

    /// A client appending to the path in [`MOCK_LLM_RECORD_LOG_ENV`].
    pub fn from_env() -> Self {
        Self::new(
            std::env::var_os(MOCK_LLM_RECORD_LOG_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        )
    }

    /// Append `req`'s record line, as request number `call`.
    fn record(&self, call: usize, req: &ChatRequest) -> Result<(), InferenceError> {
        let Some(path) = &self.log else {
            return Err(InferenceError::MissingConfig(format!(
                "TCODE_MOCK_LLM={MOCK_LLM_RECORD} needs {MOCK_LLM_RECORD_LOG_ENV} set to a log path"
            )));
        };
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let mut line = record_line(ts_ms, call, req).to_string();
        line.push('\n');
        // One write per line, so lines from concurrent asks never interleave.
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut f| f.write_all(line.as_bytes()))
            .map_err(|e| {
                InferenceError::MissingConfig(format!(
                    "RecordingEchoLlmClient: append to {}: {e}",
                    path.display()
                ))
            })
    }
}

/// The record for one request: time, request number and tool names.
fn record_line(ts_ms: u128, call: usize, req: &ChatRequest) -> Value {
    let tools: Vec<&str> = req
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.as_str())
        .collect();
    json!({"ts_ms": ts_ms, "call": call, "tools": tools})
}

#[async_trait]
impl InferenceAdapter for RecordingEchoLlmClient {
    crate::llm::mock_adapter_identity!("mock-echo-record");

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.record(self.calls.fetch_add(1, Ordering::SeqCst), req)?;
        self.echo.chat(req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{FunctionDefinition, ToolDefinition};

    fn request(tools: &[&str]) -> ChatRequest {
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
            model: "mock".to_string(),
            messages: vec![],
            temperature: None,
            max_tokens: None,
            tools: Some(tools),
            tool_choice: None,
            usage: None,
            response_schema: None,
            stop: None,
        }
    }

    /// #12655: each request appends one line holding epoch ms, its request
    /// number and its tool names in order; the answer is echo's script.
    #[tokio::test]
    async fn a_request_appends_one_line_with_its_tool_names() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let log = tmp.path().join("requests.log");
        let client = RecordingEchoLlmClient::new(Some(log.clone()));
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_millis();

        let first = request(&["mcp__trusty-search__search", "okg_search"]);
        let turn1 = client.chat(&first).await.expect("turn 1");
        assert_eq!(
            turn1.first_tool_calls()[0].function.name,
            "delegate_to_agent",
            "answers as echo"
        );
        client.chat(&request(&[])).await.expect("turn 2");

        let text = std::fs::read_to_string(&log).expect("log written");
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).expect("each line is JSON"))
            .collect();
        assert_eq!(lines.len(), 2, "one line per request: {text}");
        assert_eq!(lines[0]["call"], 0);
        assert_eq!(
            lines[0]["tools"],
            json!(["mcp__trusty-search__search", "okg_search"])
        );
        let ts = lines[0]["ts_ms"].as_u64().expect("ts_ms is a number");
        assert!(u128::from(ts) >= before, "ts_ms is epoch milliseconds");
        assert_eq!(lines[1]["call"], 1);
        assert_eq!(lines[1]["tools"], json!([]));
    }

    /// #12655: no log path fails the request rather than answering unrecorded.
    #[tokio::test]
    async fn no_log_path_fails_the_request() {
        let client = RecordingEchoLlmClient::new(None);
        let err = client.chat(&request(&["x"])).await.expect_err("no log");
        assert!(err.to_string().contains(MOCK_LLM_RECORD_LOG_ENV), "{err}");
    }
}
