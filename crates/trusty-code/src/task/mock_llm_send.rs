//! [`SendEmailLlmClient`] — the scripted `InferenceAdapter` behind
//! `TCODE_MOCK_LLM=send-email` (#12453). Split out of `task::mock_llm`
//! (`#[path = "mock_llm_send.rs"] mod mock_llm_send;`) to keep that file
//! under the 500-SLOC cap, the same split as `mock_llm_wait`.
//!
//! Why: the #12453 live check must show that a write tool's pending action
//! is refused when the "yes" comes from a non-owner channel, and that no
//! email leaves. That needs a model that calls the write tool `send_email`
//! on the installed `ta`; no other mock calls a write tool.
//! What: each ask builds a fresh client. Call 0 emits one `send_email` call
//! with a synthetic draft ([`SEND_EMAIL_TO`], [`SEND_EMAIL_SUBJECT`],
//! [`SEND_EMAIL_BODY`]). When an earlier message in the request names a
//! pending action (`Pending action <id>`, the line `ta` appends to an answer
//! that proposed one), the call carries that id as `approval_id`, so a "yes"
//! ask tries to grant it. Call 1 is the final text, quoting the
//! `send_email` result. Any later call is an error.
//! Test: `task::mock_llm::mock_llm_send::tests::send_email_mode_calls_send_email_once_then_answers`,
//! `task::mock_llm::mock_llm_send::tests::send_email_mode_carries_the_pending_approval_id`,
//! `task::mock_llm::mock_llm_send::tests::send_email_mode_is_selected_only_by_its_own_value`.

use super::*;

/// The `TCODE_MOCK_LLM` value that selects [`SendEmailLlmClient`] (#12453).
/// Test: `task::mock_llm::mock_llm_send::tests::send_email_mode_is_selected_only_by_its_own_value`.
pub const MOCK_LLM_SEND_EMAIL: &str = "send-email";

/// The write tool the script calls.
pub const SEND_EMAIL_TOOL: &str = "send_email";

/// The draft's one recipient: the RFC 2606 reserved `example.com` domain,
/// never deliverable and the form the public-content leak guard admits.
pub const SEND_EMAIL_TO: &str = "mock-recipient@example.com";

/// The draft's subject.
pub const SEND_EMAIL_SUBJECT: &str = "Mock send_email check";

/// The draft's body.
pub const SEND_EMAIL_BODY: &str = "Synthetic draft from TCODE_MOCK_LLM=send-email. Do not send.";

/// The marker `ta` puts before a pending action's id in an answer.
const PENDING_MARKER: &str = "Pending action ";

/// Scripted client for [`MOCK_LLM_SEND_EMAIL`]: one `send_email` call, then
/// a final text turn quoting its result.
///
/// Running past the answer returns an `InferenceError`, as every scripted
/// client here does.
/// Test: `task::mock_llm::mock_llm_send::tests::send_email_mode_calls_send_email_once_then_answers`.
pub struct SendEmailLlmClient {
    cursor: AtomicUsize,
}

impl SendEmailLlmClient {
    /// Construct a fresh client at the start of its script.
    pub fn new() -> Self {
        Self {
            cursor: AtomicUsize::new(0),
        }
    }
}

impl Default for SendEmailLlmClient {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl InferenceAdapter for SendEmailLlmClient {
    crate::llm::mock_adapter_identity!("mock-send-email");

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
        let fixture = match idx {
            0 => send_email_response(pending_approval_id(req).as_deref()),
            1 => stop_response(&final_text(req)),
            _ => {
                return Err(InferenceError::MissingConfig(format!(
                    "SendEmailLlmClient script exhausted at call {idx}"
                )));
            }
        };
        serde_json::from_value(fixture).map_err(|e| {
            InferenceError::MissingConfig(format!("SendEmailLlmClient: invalid fixture: {e}"))
        })
    }
}

/// The id after the last [`PENDING_MARKER`] in any message of `req`, if any.
fn pending_approval_id(req: &ChatRequest) -> Option<String> {
    req.messages
        .iter()
        .rev()
        .filter_map(|m| m.content.as_deref())
        .find_map(|text| {
            let (_, rest) = text.rsplit_once(PENDING_MARKER)?;
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            (!id.is_empty()).then_some(id)
        })
}

/// The final answer: the last `send_email` tool result, quoted.
fn final_text(req: &ChatRequest) -> String {
    let result = req
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "tool")
        .and_then(|m| m.content.as_deref())
        .unwrap_or("(no tool result)");
    format!("mock send-email: {SEND_EMAIL_TOOL} returned: {result}")
}

/// The one `send_email` call, with `approval_id` when one is pending.
fn send_email_response(approval_id: Option<&str>) -> Value {
    let mut args = json!({
        "to": [SEND_EMAIL_TO],
        "subject": SEND_EMAIL_SUBJECT,
        "body": SEND_EMAIL_BODY,
    });
    if let Some(id) = approval_id {
        args["approval_id"] = json!(id);
    }
    json!({
        "id": "mock-send-email",
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call-send-email",
                    "type": "function",
                    "function": {
                        "name": SEND_EMAIL_TOOL,
                        "arguments": args.to_string()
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
    use crate::llm::ChatMessage;

    fn request(messages: Vec<ChatMessage>) -> ChatRequest {
        ChatRequest {
            model: "mock".to_string(),
            messages,
            temperature: None,
            max_tokens: None,
            tools: None,
            tool_choice: None,
            usage: None,
            response_schema: None,
            stop: None,
        }
    }

    /// The parsed arguments of the turn's only tool call, asserting it is
    /// `send_email`.
    fn send_email_args(turn: &ChatResponse) -> Value {
        let calls = turn.first_tool_calls();
        assert_eq!(calls.len(), 1, "exactly one tool call per turn");
        assert_eq!(calls[0].function.name, SEND_EMAIL_TOOL);
        serde_json::from_str(&calls[0].function.arguments).expect("arguments are JSON")
    }

    /// One `send_email` call with the synthetic draft and no `approval_id`,
    /// then a final text quoting the tool result, then an error.
    #[tokio::test]
    async fn send_email_mode_calls_send_email_once_then_answers() {
        let client = SendEmailLlmClient::new();
        let first = client
            .chat(&request(vec![ChatMessage::user("Email the test draft.")]))
            .await
            .expect("send_email turn");
        let args = send_email_args(&first);
        assert_eq!(
            args,
            json!({"to": [SEND_EMAIL_TO], "subject": SEND_EMAIL_SUBJECT, "body": SEND_EMAIL_BODY})
        );

        let result = ChatMessage::tool_result("call-send-email", SEND_EMAIL_TOOL, "refused");
        let answer = client
            .chat(&request(vec![ChatMessage::user("Email it."), result]))
            .await
            .expect("answer turn");
        assert!(
            answer.first_tool_calls().is_empty(),
            "the answer calls no tool"
        );
        let text = answer.choices[0]
            .message
            .content
            .clone()
            .unwrap_or_default();
        assert_eq!(text, "mock send-email: send_email returned: refused");

        assert!(
            client.chat(&request(vec![])).await.is_err(),
            "the script must not call send_email a second time"
        );
    }

    /// A "yes" ask whose history holds `ta`'s pending-action line sends that
    /// id, so the call tries to grant it.
    #[tokio::test]
    async fn send_email_mode_carries_the_pending_approval_id() {
        let client = SendEmailLlmClient::new();
        let turn = client
            .chat(&request(vec![
                ChatMessage::assistant(
                    "Draft ready.\n\nPending action wa-0123abcdef (reply yes to approve):\n```",
                ),
                ChatMessage::user("yes"),
            ]))
            .await
            .expect("send_email turn");
        assert_eq!(send_email_args(&turn)["approval_id"], "wa-0123abcdef");
    }

    /// `send-email` builds this client; unset and every other mock value do
    /// not.
    #[tokio::test]
    async fn send_email_mode_is_selected_only_by_its_own_value() {
        let guard = MOCK_LLM_ENV_LOCK.lock().await;
        let mut names = Vec::new();
        for value in [
            Some(MOCK_LLM_SEND_EMAIL),
            None,
            Some(MOCK_LLM_ECHO),
            Some(MOCK_LLM_ECHO_FANOUT),
            Some(MOCK_LLM_ECHO_RECALL),
            Some(MOCK_LLM_ECHO_SEARCH),
            Some(MOCK_LLM_ECHO_SOAK),
            Some(MOCK_LLM_ECHO_SOAK_LOAD),
            Some(MOCK_LLM_ECHO_SLOW),
            Some(MOCK_LLM_ECHO_WAIT),
            // #14139: the near-miss "send_email" now refuses; see
            // `unknown_mock_mode_refuses_and_never_builds_the_live_client`.
        ] {
            // SAFETY: test-only env mutation; serialized by `MOCK_LLM_ENV_LOCK`.
            unsafe {
                match value {
                    Some(v) => std::env::set_var(MOCK_LLM_ENV, v),
                    None => std::env::remove_var(MOCK_LLM_ENV),
                }
            }
            let built = build_llm_client();
            // SAFETY: as above.
            unsafe {
                std::env::remove_var(MOCK_LLM_ENV);
            }
            let client = built.unwrap_or_else(|e| panic!("{value:?} must construct: {e:?}"));
            names.push((value, client.name() == "mock-send-email"));
        }
        drop(guard);

        assert_eq!(names[0], (Some(MOCK_LLM_SEND_EMAIL), true));
        for (value, selected) in &names[1..] {
            assert!(!selected, "{value:?} must not select the send-email mock");
        }
    }
}
