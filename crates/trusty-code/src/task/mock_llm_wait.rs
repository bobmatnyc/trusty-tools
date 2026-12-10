//! [`WaitEchoLlmClient`] — the scripted `InferenceAdapter` behind
//! `TCODE_MOCK_LLM=echo-wait` (#12453). Split out of `task::mock_llm`
//! (`#[path = "mock_llm_wait.rs"] mod mock_llm_wait;`) to keep that file
//! under the 500-SLOC cap, the same split as `mock_llm_soak`.
//!
//! Why: a live check must cancel a `ta ask` mid-turn, so the turn has to last
//! several seconds. `echo-slow` waits in a `bash` tool the ask engine never
//! registers, so under `ta ask` it answers at once. The agent loop reads its
//! cancel flag only at a turn boundary, so one long sleep inside `chat` would
//! run to the end and answer after a hang-up.
//! What: the wait is cut into [`WAIT_SLICES`] slices. Each `chat` call sleeps
//! one slice, then calls [`WAIT_TOOL_NAME`], a tool no registry holds; the
//! loop answers it with a recoverable unknown-tool error and reaches a turn
//! boundary, where a set cancel flag ends the run. After the last slice the
//! client returns the echo answer. Six calls fit under the ask engine's
//! default `max_turns` of 8.
//! Test: `task::mock_llm::mock_llm_wait::tests::echo_wait_slices_then_answers`;
//! the ask daemon's cancel path in trusty-assistants
//! `ask::daemon::tests::a_hang_up_during_echo_wait_ends_the_ask_within_a_slice`.

use std::time::Duration;

use super::*;

/// The `TCODE_MOCK_LLM` value that selects [`WaitEchoLlmClient`] (#12453).
/// Test: `task::mock_llm::mock_llm_wait::tests::echo_wait_is_selected_only_by_its_own_value`.
pub const MOCK_LLM_ECHO_WAIT: &str = "echo-wait";

/// How many wait slices run before the answer.
pub const WAIT_SLICES: usize = 5;

/// How long one slice sleeps: the most a cancel waits to be seen.
pub const WAIT_SLICE: Duration = Duration::from_secs(2);

/// The tool each slice calls. No registry holds it, so the call fails
/// recoverably and the loop goes on to its next turn boundary.
pub const WAIT_TOOL_NAME: &str = "mock_echo_wait_slice";

/// The final answer: the same text `echo` gives under `ta ask`.
pub const WAIT_ECHO_ANSWER: &str = "engineer: echoed hello-from-mock-engineer";

/// Scripted client for [`MOCK_LLM_ECHO_WAIT`]: [`WAIT_SLICES`] slept
/// unknown-tool turns, then [`WAIT_ECHO_ANSWER`].
///
/// Running past the answer returns an `InferenceError`, as every scripted
/// client here does.
/// Test: `task::mock_llm::mock_llm_wait::tests::echo_wait_slices_then_answers`.
pub struct WaitEchoLlmClient {
    cursor: AtomicUsize,
    slice: Duration,
}

impl WaitEchoLlmClient {
    /// A client that sleeps [`WAIT_SLICE`] per slice.
    pub fn new() -> Self {
        Self::with_slice(WAIT_SLICE)
    }

    /// A client that sleeps `slice` per slice; tests use a short one.
    pub fn with_slice(slice: Duration) -> Self {
        Self {
            cursor: AtomicUsize::new(0),
            slice,
        }
    }
}

impl Default for WaitEchoLlmClient {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl InferenceAdapter for WaitEchoLlmClient {
    crate::llm::mock_adapter_identity!("mock-echo-wait");

    async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
        let fixture = if idx < WAIT_SLICES {
            tokio::time::sleep(self.slice).await;
            wait_slice_response(idx)
        } else if idx == WAIT_SLICES {
            stop_response(WAIT_ECHO_ANSWER)
        } else {
            return Err(InferenceError::MissingConfig(format!(
                "WaitEchoLlmClient script exhausted at call {idx}"
            )));
        };
        serde_json::from_value(fixture).map_err(|e| {
            InferenceError::MissingConfig(format!("WaitEchoLlmClient: invalid fixture: {e}"))
        })
    }
}

/// One slice's turn: a call to [`WAIT_TOOL_NAME`].
fn wait_slice_response(idx: usize) -> Value {
    json!({
        "id": format!("mock-wait-{idx}"),
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": format!("call-wait-{idx}"),
                    "type": "function",
                    "function": {
                        "name": WAIT_TOOL_NAME,
                        "arguments": json!({"slice": idx}).to_string()
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `echo-wait` selects this client; it slices, answers, then refuses.
    #[tokio::test]
    async fn echo_wait_slices_then_answers() {
        let guard = MOCK_LLM_ENV_LOCK.lock().await;
        // SAFETY: test-only env mutation; serialized by `MOCK_LLM_ENV_LOCK`.
        unsafe {
            std::env::set_var(MOCK_LLM_ENV, MOCK_LLM_ECHO_WAIT);
        }
        let built = build_llm_client();
        unsafe {
            std::env::remove_var(MOCK_LLM_ENV);
        }
        drop(guard);
        let built = built.expect("echo-wait must construct");
        assert_eq!(built.name(), "mock-echo-wait");

        let client = WaitEchoLlmClient::with_slice(Duration::from_millis(1));
        let req = ChatRequest {
            model: "mock".to_string(),
            messages: vec![],
            temperature: None,
            max_tokens: None,
            tools: None,
            tool_choice: None,
            usage: None,
            response_schema: None,
            stop: None,
        };
        for slice in 0..WAIT_SLICES {
            let turn = client.chat(&req).await.expect("slice turn");
            let calls = turn.first_tool_calls();
            assert_eq!(calls.len(), 1, "slice {slice}");
            assert_eq!(calls[0].function.name, WAIT_TOOL_NAME);
        }
        let answer = client.chat(&req).await.expect("answer turn");
        assert!(answer.first_tool_calls().is_empty());
        assert!(
            client.chat(&req).await.is_err(),
            "the script must not silently repeat"
        );
    }

    /// The wait client is reachable only through `TCODE_MOCK_LLM=echo-wait`:
    /// unset builds the real client, and `echo` builds the echo client.
    #[tokio::test]
    async fn echo_wait_is_selected_only_by_its_own_value() {
        let guard = MOCK_LLM_ENV_LOCK.lock().await;
        let mut names = Vec::new();
        for value in [Some(MOCK_LLM_ECHO_WAIT), None, Some(MOCK_LLM_ECHO)] {
            // SAFETY: test-only env mutation; serialized by `MOCK_LLM_ENV_LOCK`.
            unsafe {
                match value {
                    Some(v) => std::env::set_var(MOCK_LLM_ENV, v),
                    None => std::env::remove_var(MOCK_LLM_ENV),
                }
            }
            let built = build_llm_client();
            unsafe {
                std::env::remove_var(MOCK_LLM_ENV);
            }
            let client = built.unwrap_or_else(|e| panic!("{value:?} must construct: {e:?}"));
            names.push((value, client.name().to_string()));
        }
        drop(guard);

        assert_eq!(
            names,
            vec![
                (Some(MOCK_LLM_ECHO_WAIT), "mock-echo-wait".to_string()),
                (None, "dispatching".to_string()),
                (Some(MOCK_LLM_ECHO), "mock-echo".to_string()),
            ]
        );
    }
}
