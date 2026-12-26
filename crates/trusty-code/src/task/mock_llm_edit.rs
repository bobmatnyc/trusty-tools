//! [`EditEchoLlmClient`] — the scripted `InferenceAdapter` behind
//! `TCODE_MOCK_LLM=echo-edit` (#14140). Split out of `task::mock_llm`
//! (`#[path = "mock_llm_edit.rs"] mod mock_llm_edit;`) for the 500-SLOC cap,
//! like `mock_llm_wait`; `use super::*` pulls in the parent's types.
//!
//! Why: the trusty-cloud mock rehearsal needs one run that delegates to the
//! micro coder, leaves a non-empty patch, and stays open long enough for a
//! `tc-run send` to reach the PM's next request. `echo`'s bash call edits
//! nothing, and `echo-wait` never delegates.
//! What: PM delegates to `python-engineer`; the coder's one `bash` call
//! appends [`EDIT_LINE`] to [`EDIT_FILE`] in the project, then sleeps
//! [`EDIT_WAIT`]. The PM is blocked in the delegation during that sleep, and
//! its steering inbox stays open, so a `session.send` sent then is in the
//! PM's next request. The coder then stops, and the PM stops. A steer that
//! arrives during the PM's last call continues the run; the PM answers up to
//! [`EDIT_EXTRA_PM_TURNS`] more times before the script refuses.
//! Test: `task::mock_llm::mock_llm_edit::tests::echo_edit_script_delegates_edits_and_stops`,
//! `task::micro_delegate_tests::echo_edit_edits_the_tree_and_records_the_steer`.

use std::time::Duration;

use super::*;

/// The `TCODE_MOCK_LLM` value that selects [`EditEchoLlmClient`] (#14140).
pub const MOCK_LLM_ECHO_EDIT: &str = "echo-edit";

/// The file the coder's `bash` call appends to, relative to the project.
pub const EDIT_FILE: &str = "tc_mock_edit.txt";

/// The line the coder appends to [`EDIT_FILE`].
pub const EDIT_LINE: &str = "tc-mock-edit";

/// How long the coder's `bash` call sleeps after the edit: the window for a
/// `session.send` to land before the PM's next request.
pub const EDIT_WAIT: Duration = Duration::from_secs(10);

/// PM answers allowed after its first stop, for steers that continue the run.
pub const EDIT_EXTRA_PM_TURNS: usize = 2;

/// Scripted client for [`MOCK_LLM_ECHO_EDIT`]; see the module docs.
///
/// Test: `task::mock_llm::mock_llm_edit::tests::echo_edit_script_delegates_edits_and_stops`.
pub struct EditEchoLlmClient {
    cursor: AtomicUsize,
    wait_secs: u64,
}

impl EditEchoLlmClient {
    /// A client whose coder sleeps [`EDIT_WAIT`] after the edit.
    pub fn new() -> Self {
        Self::with_wait_secs(EDIT_WAIT.as_secs())
    }

    /// A client whose coder sleeps `wait_secs` after the edit; tests use 1-3.
    pub fn with_wait_secs(wait_secs: u64) -> Self {
        Self {
            cursor: AtomicUsize::new(0),
            wait_secs,
        }
    }

    /// The coder's one shell command: append the line, then wait.
    pub fn edit_command(&self) -> String {
        format!(
            "printf '%s\\n' {EDIT_LINE} >> {EDIT_FILE} && sleep {}",
            self.wait_secs
        )
    }
}

impl Default for EditEchoLlmClient {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl InferenceAdapter for EditEchoLlmClient {
    crate::llm::mock_adapter_identity!("mock-echo-edit");

    async fn chat(&self, _req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
        let fixture = match idx {
            0 => delegate_response(),
            1 => bash_response_named("call-edit", &self.edit_command()),
            2 => stop_response(&format!("engineer: appended {EDIT_LINE} to {EDIT_FILE}")),
            3 => stop_response("pm: task complete"),
            n if n <= 3 + EDIT_EXTRA_PM_TURNS => stop_response("pm: steer read"),
            _ => {
                return Err(InferenceError::MissingConfig(format!(
                    "EditEchoLlmClient script exhausted at call {idx}"
                )));
            }
        };
        serde_json::from_value(fixture).map_err(|e| {
            InferenceError::MissingConfig(format!("EditEchoLlmClient: invalid fixture: {e}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ChatRequest {
        ChatRequest {
            model: "mock".to_string(),
            messages: vec![],
            temperature: None,
            max_tokens: None,
            tools: None,
            tool_choice: None,
            usage: None,
            response_schema: None,
            stop: None,
        }
    }

    /// #14140: `echo-edit` selects this client; its script delegates, makes
    /// one editing `bash` call, stops twice, allows the steer turns, then
    /// refuses.
    #[tokio::test]
    async fn echo_edit_script_delegates_edits_and_stops() {
        let guard = MOCK_LLM_ENV_LOCK.lock().await;
        // SAFETY: test-only env mutation; serialized by `MOCK_LLM_ENV_LOCK`.
        unsafe {
            std::env::set_var(MOCK_LLM_ENV, MOCK_LLM_ECHO_EDIT);
        }
        let built = build_llm_client();
        unsafe {
            std::env::remove_var(MOCK_LLM_ENV);
        }
        drop(guard);
        assert_eq!(built.expect("echo-edit builds").name(), "mock-echo-edit");

        let client = EditEchoLlmClient::with_wait_secs(1);
        let req = request();
        let delegate = client.chat(&req).await.expect("turn 0");
        assert_eq!(
            delegate.first_tool_calls()[0].function.name,
            "delegate_to_agent"
        );
        let bash = client.chat(&req).await.expect("turn 1");
        let call = &bash.first_tool_calls()[0].function;
        assert_eq!(call.name, "bash");
        let args: Value = serde_json::from_str(&call.arguments).expect("JSON arguments");
        assert_eq!(
            args["command"],
            "printf '%s\\n' tc-mock-edit >> tc_mock_edit.txt && sleep 1"
        );
        for turn in 2..=3 + EDIT_EXTRA_PM_TURNS {
            let stop = client.chat(&req).await.expect("stop turn");
            assert!(stop.first_tool_calls().is_empty(), "turn {turn}");
        }
        assert!(
            client.chat(&req).await.is_err(),
            "the script must not silently repeat"
        );
    }
}
