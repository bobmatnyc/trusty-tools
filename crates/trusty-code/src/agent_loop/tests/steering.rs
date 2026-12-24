//! Regression guards for `session.send` steering a running loop (#12707).
//!
//! Why: a message sent to a working session must reach the model on the
//! run's next request; before #12707 it reached only the event log.
//! What: a scripted client queues text on the loop's [`SteerInbox`] while
//! one `chat` call is in flight, the way `session.send` does from another
//! task, then the test reads what the NEXT request carried.
//! Test: this module is itself the test surface.

use super::*;
use crate::agent_loop::SteerInbox;

/// The text every test here sends mid-run.
const STEER: &str = "stop and edit b.rs instead";

/// A [`ScriptedLlm`] that pushes [`STEER`] onto an inbox during call
/// `steer_at`, as a concurrent `session.send` would.
struct SteeringLlm {
    inner: ScriptedLlm,
    inbox: SteerInbox,
    steer_at: usize,
}

#[async_trait]
impl InferenceAdapter for SteeringLlm {
    crate::llm::mock_adapter_identity!("mock-steering");

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        if self.inner.calls() == self.steer_at {
            self.inbox.push(STEER);
        }
        self.inner.chat(req).await
    }
}

/// Whether `messages` holds a `user` turn whose text is exactly [`STEER`].
fn carries_steer(messages: &[crate::llm::ChatMessage]) -> bool {
    messages
        .iter()
        .any(|m| m.role == "user" && m.content.as_deref() == Some(STEER))
}

/// A send that lands while a tool-calling turn's LLM call is in flight
/// reaches the very next request as a `user` turn, and not the first one.
///
/// Why: this is the #12707 done-when at loop level.
/// What: call 0 calls `echo` and queues the steer; call 1 stops. Asserts
/// request 0 lacks the text, request 1 carries it, and the inbox is drained.
/// Test: this test.
#[tokio::test]
async fn steer_sent_during_a_tool_turn_reaches_the_next_request() {
    let inbox = SteerInbox::default();
    let llm = Arc::new(SteeringLlm {
        inner: ScriptedLlm::from_json(&[tool_call_response("c1", "hi"), stop_response("done")]),
        inbox: inbox.clone(),
        steer_at: 0,
    });
    let agent = AgentLoop::new(
        AgentLoopConfig::default(),
        llm.clone(),
        registry_with_echo(false),
    )
    .with_steer_inbox(inbox.clone());

    agent.run("sys", "task").await.expect("run completes");

    let requests = llm.inner.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        !carries_steer(&requests[0]),
        "sent after request 0 was built"
    );
    assert!(
        carries_steer(&requests[1]),
        "the next request must carry the sent text as a user turn: {:?}",
        requests[1]
    );
    assert!(inbox.is_empty(), "the loop must drain what it delivered");
}

/// A send that lands during what would be the run's final turn (no tool
/// calls) keeps the run going for one more request that carries it.
///
/// Why: without this, a message sent while the model writes its answer is
/// dropped when the run returns, so it never changes what the run does.
/// What: call 0 answers with plain text and queues the steer; call 1 stops.
/// Asserts two calls were made and request 1 carries the text.
/// Test: this test.
#[tokio::test]
async fn steer_sent_during_the_final_turn_continues_the_run() {
    let inbox = SteerInbox::default();
    let llm = Arc::new(SteeringLlm {
        inner: ScriptedLlm::from_json(&[stop_response("first answer"), stop_response("revised")]),
        inbox: inbox.clone(),
        steer_at: 0,
    });
    let agent = AgentLoop::new(
        AgentLoopConfig::default(),
        llm.clone(),
        registry_with_echo(false),
    )
    .with_steer_inbox(inbox);

    let out = agent.run("sys", "task").await.expect("run completes");

    assert_eq!(
        llm.inner.calls(),
        2,
        "a waiting message earns one more turn"
    );
    assert!(carries_steer(&llm.inner.requests()[1]));
    assert!(out.content.contains("revised"));
}
