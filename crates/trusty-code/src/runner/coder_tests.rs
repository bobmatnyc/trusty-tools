//! Tests for a delegated coder run under a [`CoderHarness`] (#14138).
//!
//! Why: the harness is the seam a refusing sandbox is faked through, so the
//! refusal arm is provable on every platform, without Landlock.
//! What: a scripted model, a factory that counts its builds, and two harnesses:
//! one that refuses as a kernel without Landlock ABI 3 does, one that serves a
//! prompt and a single `bash`.
//! Test: each function is its own test case.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::coder::{CoderHarness, CoderRun, delegate_agent_id};
use super::{InProcessAgentRunner, RegistryFactory};
use crate::agent_loop::ToolEventSink;
use crate::agents::AgentConfig;
use crate::llm::{ChatRequest, ChatResponse, InferenceAdapter, InferenceError};
use crate::mode::HarnessMode;
use crate::tools::{DelegateToAgentTool, RunContext, ToolExecutor, ToolRegistry, ToolResult};

/// The error text the Linux backend gives on a kernel without Landlock ABI 3.
const LANDLOCK_REFUSAL: &str = "micro mode cannot use its sandbox: cannot set up Landlock, which \
must be ABI 3 or newer (Linux 6.2): Landlock is not supported by the running kernel";

/// The prompt the serving harness gives its coder.
const CODER_PROMPT: &str = "MICRO PROMPT: your only tool is bash.";

/// Replays replies in order and keeps every request.
struct Script {
    replies: Vec<Value>,
    seen: Mutex<Vec<ChatRequest>>,
}

impl Script {
    fn new(replies: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            replies,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.seen.lock().expect("requests lock").clone()
    }
}

#[async_trait]
impl InferenceAdapter for Script {
    crate::llm::mock_adapter_identity!("mock-coder-script");

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let turn = {
            let mut seen = self.seen.lock().expect("requests lock");
            seen.push(req.clone());
            seen.len() - 1
        };
        let reply = self.replies.get(turn).ok_or_else(|| {
            InferenceError::MissingConfig(format!("script exhausted at call {turn}"))
        })?;
        serde_json::from_value(reply.clone())
            .map_err(|e| InferenceError::MissingConfig(e.to_string()))
    }
}

fn bash_call() -> Value {
    json!({
        "id": "call",
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "c1",
                    "type": "function",
                    "function": {"name": "bash", "arguments": "{\"command\":\"echo hi\"}"}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
}

fn say(text: &str) -> Value {
    json!({
        "id": "say",
        "choices": [{
            "message": {"role": "assistant", "content": text, "tool_calls": []},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
}

/// A `bash` that runs nothing and counts its calls.
#[derive(Default)]
struct FakeBash {
    calls: AtomicUsize,
}

#[async_trait]
impl ToolExecutor for FakeBash {
    fn name(&self) -> &str {
        "bash"
    }

    // #14138: the OpenAI tool shape `tool_definitions` parses; a bare
    // parameters object is dropped as unparseable, so no tool is advertised.
    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "bash",
                "description": "fake bash",
                "parameters": {"type": "object", "properties": {"command": {"type": "string"}}}
            }
        })
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        self.calls.fetch_add(1, Ordering::SeqCst);
        ToolResult::ok("hi")
    }
}

/// Counts how often the runner asked it for the normal tools.
#[derive(Default)]
struct CountingFactory {
    builds: AtomicUsize,
}

#[async_trait]
impl RegistryFactory for CountingFactory {
    async fn build(&self, _agent: &AgentConfig, _ctx: &RunContext) -> Arc<ToolRegistry> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(FakeBash::default()));
        Arc::new(reg)
    }
}

/// Refuses every agent the way a kernel without Landlock ABI 3 does.
struct NoLandlock;

#[async_trait]
impl CoderHarness for NoLandlock {
    fn mode(&self) -> HarnessMode {
        HarnessMode::Micro
    }

    async fn prepare(&self, _agent: &AgentConfig) -> Result<CoderRun, String> {
        Err(LANDLOCK_REFUSAL.to_string())
    }
}

/// Serves a fixed prompt and one `bash`.
struct Serving {
    bash: Arc<FakeBash>,
}

#[async_trait]
impl CoderHarness for Serving {
    fn mode(&self) -> HarnessMode {
        HarnessMode::Micro
    }

    async fn prepare(&self, _agent: &AgentConfig) -> Result<CoderRun, String> {
        let mut tools = ToolRegistry::new();
        tools.register(Arc::clone(&self.bash) as Arc<dyn ToolExecutor>);
        Ok(CoderRun {
            prompt: CODER_PROMPT.to_string(),
            tools,
            drop_file: None,
        })
    }
}

/// Records each delegation's spawn as `agent id`.
#[derive(Default)]
struct Spawns {
    seen: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl ToolEventSink for Spawns {
    async fn tool_started(&self, _: &str, _: &str, _: &str, _: &str, _: &str) {}
    async fn tool_finished(&self, _: &str, _: &str, _: &str, _: &str, _: bool, _: &str) {}
    async fn tool_error(&self, _: &str, _: &str, _: &str, _: &str, _: &str) {}
    async fn agent_spawned(&self, agent: &str, agent_id: &str, _task: &str) {
        let spawn = (agent.to_string(), agent_id.to_string());
        self.seen.lock().expect("spawns lock").push(spawn);
    }
}

/// An agents directory holding the card `coder`.
fn agents() -> TempDir {
    let dir = tempfile::tempdir().expect("agents tempdir");
    std::fs::write(
        dir.path().join("coder.md"),
        "---\nname: coder\nmodel: deepseek/deepseek-chat\n---\n\nYou code.\n",
    )
    .expect("write coder.md");
    dir
}

/// A refused harness fails the delegation with the refusal, through the PM's
/// own `delegate_to_agent`. The coder's model is never called and the normal
/// tools are never built, so no unsandboxed coder runs in its place.
#[tokio::test]
async fn a_refused_harness_fails_the_delegation_and_builds_no_tools() {
    let dir = agents();
    let llm = Script::new(vec![say("unreachable")]);
    let factory = Arc::new(CountingFactory::default());
    let runner = InProcessAgentRunner::new(llm.clone(), factory.clone(), dir.path())
        .with_coder_harness(Arc::new(NoLandlock));
    let delegate =
        DelegateToAgentTool::new(Arc::new(runner)).with_config_dir(dir.path().to_path_buf());

    let result = delegate
        .execute(json!({"agent_name": "coder", "task": "write the file"}))
        .await;

    assert!(result.is_error(), "{}", result.content());
    assert!(
        result.content().contains("cannot run as a micro coder")
            && result.content().contains("Landlock, which must be ABI 3"),
        "the PM is told why: {}",
        result.content()
    );
    assert_eq!(llm.requests().len(), 0, "the coder's model was called");
    assert_eq!(
        factory.builds.load(Ordering::SeqCst),
        0,
        "normal tools built"
    );
}

/// A serving harness's prompt, tool and mode replace the factory's: the coder
/// sees one `bash` and the harness's prompt, and its spawn carries `micro-`.
#[tokio::test]
async fn a_serving_harness_runs_the_coder_with_its_prompt_and_tool() {
    let dir = agents();
    let llm = Script::new(vec![bash_call(), say("done")]);
    let factory = Arc::new(CountingFactory::default());
    let bash = Arc::new(FakeBash::default());
    let sink = Arc::new(Spawns::default());
    let runner = InProcessAgentRunner::new(llm.clone(), factory.clone(), dir.path())
        .with_tool_event_sink(sink.clone())
        .with_coder_harness(Arc::new(Serving {
            bash: Arc::clone(&bash),
        }));

    let out = crate::tools::AgentRunner::run(&runner, "coder", "write the file")
        .await
        .expect("the coder runs");

    assert!(out.content.contains("done"), "{}", out.content);
    assert_eq!(bash.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        factory.builds.load(Ordering::SeqCst),
        0,
        "normal tools built"
    );
    for request in llm.requests() {
        let tools: Vec<String> = request
            .tools
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|t| t.function.name.clone())
            .collect();
        assert_eq!(tools, ["bash"]);
        let system = request.messages.iter().find(|m| m.role == "system");
        assert_eq!(
            system.and_then(|m| m.content.as_deref()),
            Some(CODER_PROMPT)
        );
    }
    let spawns = sink.seen.lock().expect("spawns lock").clone();
    assert_eq!(spawns.len(), 1);
    assert_eq!(spawns[0].0, "coder");
    assert!(spawns[0].1.starts_with("micro-"), "{:?}", spawns[0]);
}

/// A micro coder's id leads with its mode; any other delegate's stays a UUID.
#[test]
fn the_agent_id_names_the_coders_mode() {
    let micro = delegate_agent_id(Some(HarnessMode::Micro));
    let rest = micro.strip_prefix("micro-").expect("a micro- prefix");
    assert!(uuid::Uuid::parse_str(rest).is_ok(), "{micro}");
    let plain = delegate_agent_id(None);
    assert!(uuid::Uuid::parse_str(&plain).is_ok(), "{plain}");
}
