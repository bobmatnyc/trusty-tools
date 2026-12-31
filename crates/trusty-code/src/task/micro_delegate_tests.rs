//! Tests for a micro coder delegated by a normal-mode PM (#14138).
//!
//! Why: the promises are about one run, so the tests start it the way the
//! daemon does, through `spawn_task_run` or `task.run`, and look at the
//! requests, the events and the files.
//! What: [`Setup`] is a project, a directory beside it and two agent cards;
//! [`Script`] replays replies and keeps every request. The sandbox is real
//! here; its refusal under a kernel without Landlock ABI 3 is faked in
//! `runner::coder_tests`.
//! Test: each function is its own test case.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::micro_delegate::parse_request;
use crate::agent_loop::telemetry;
use crate::binding::ProjectBinding;
use crate::events::Event;
use crate::jsonrpc::{ConnectionContext, Request, Router};
use crate::llm::{ChatRequest, ChatResponse, InferenceAdapter, InferenceError};
use crate::mode::{HarnessMode, MODE_ENV_LOCK, MODE_ENV_VAR};
use crate::permissions::PermissionMode;
use crate::session::{Session, SessionRegistry, SessionStatus};
use crate::task::mock_llm::{MOCK_LLM_ECHO, MOCK_LLM_ENV, MOCK_LLM_ENV_LOCK};
use crate::task::{TaskRunParams, spawn_task_run};

/// The coder card of most tests: a model, and no rules of its own.
const CODER_CARD: &str = "model: anthropic/claude-sonnet-4-5";

/// A project, a directory beside it and an agents directory holding `pm` and
/// `python-engineer`, the agent the PM delegates to.
struct Setup {
    _base: TempDir,
    work: PathBuf,
    outside: PathBuf,
    agents: PathBuf,
}

impl Setup {
    /// `coder` is the frontmatter of `python-engineer`, beside its name.
    fn new(coder: &str) -> Self {
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().canonicalize().expect("canonical tempdir");
        let dir = |name: &str| {
            let path = root.join(name);
            std::fs::create_dir(&path).expect("create a fixture directory");
            path
        };
        let setup = Self {
            work: dir("work"),
            outside: dir("outside"),
            agents: dir("agents"),
            _base: base,
        };
        for (name, front) in [("python-engineer", coder), ("pm", CODER_CARD)] {
            std::fs::write(
                setup.agents.join(format!("{name}.md")),
                format!("---\nname: {name}\n{front}\n---\n\nCARD BODY of {name}.\n"),
            )
            .expect("write an agent card");
        }
        setup
    }

    fn binding(&self) -> ProjectBinding {
        ProjectBinding::resolve(Some(self.work.clone())).expect("bind the project")
    }

    /// A normal-mode PM run whose delegates are micro coders.
    fn params(&self, session_id: &str) -> TaskRunParams {
        TaskRunParams {
            session_id: session_id.to_string(),
            task: "do the task".to_string(),
            agent_name: "pm".to_string(),
            binding: self.binding(),
            agents_dir: self.agents.clone(),
            model_override: None,
            engineer_provider: None,
            pm_model: None,
            max_turns: None,
            mode: HarnessMode::DailyDriver,
            deadline_secs: None,
            telemetry_data_dir: Some(telemetry::test_temp_dir("micro-delegate")),
            permission_broker: None,
            permission_mode: PermissionMode::Default,
            managed_session_id: None,
            pm_guard_path: None,
            no_delegate: false,
            micro_coder: true,
        }
    }

    /// Start one run on a new session; returns the registry and the id.
    fn start(&self, llm: &Arc<Script>) -> (Arc<SessionRegistry>, String) {
        let registry = Arc::new(SessionRegistry::new());
        let id = registry
            .create("t".to_string(), None, ProjectBinding::None)
            .id;
        let adapter: Arc<dyn InferenceAdapter> = llm.clone();
        spawn_task_run(Arc::clone(&registry), adapter, self.params(&id)).expect("the run starts");
        (registry, id)
    }
}

async fn wait_until_done(registry: &SessionRegistry, id: &str) -> Session {
    let limit = Instant::now() + Duration::from_secs(60);
    loop {
        let session = registry.status(id).expect("the session exists");
        if session.status.is_terminal() {
            return session;
        }
        assert!(Instant::now() < limit, "the run did not end");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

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
    crate::llm::mock_adapter_identity!("mock-micro-delegate-script");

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

/// A reply that calls one tool.
fn call(tool: &str, args: Value) -> Value {
    json!({
        "id": "call",
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "c1",
                    "type": "function",
                    "function": {"name": tool, "arguments": args.to_string()}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
}

fn delegate() -> Value {
    call(
        "delegate_to_agent",
        json!({"agent_name": "python-engineer", "task": "write the file"}),
    )
}

fn bash(command: &str) -> Value {
    call("bash", json!({"command": command}))
}

/// A plain reply, with no tool call.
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

fn tool_names(request: &ChatRequest) -> Vec<String> {
    let tools = request.tools.as_deref().unwrap_or_default();
    tools.iter().map(|t| t.function.name.clone()).collect()
}

fn system_prompt(request: &ChatRequest) -> String {
    request
        .messages
        .iter()
        .find(|m| m.role == "system")
        .and_then(|m| m.content.clone())
        .unwrap_or_default()
}

/// Every tool result in `request`, joined.
fn tool_results(request: &ChatRequest) -> String {
    let results = request.messages.iter().filter(|m| m.role == "tool");
    let texts: Vec<String> = results.filter_map(|m| m.content.clone()).collect();
    texts.join("\n")
}

/// The PM keeps its tools and prompt; the coder it delegates to sees only
/// `bash` and micro's prompt, and its shell cannot write outside the project.
#[tokio::test]
async fn a_pm_delegates_to_a_micro_coder_with_bash_only() {
    let setup = Setup::new(CODER_CARD);
    let target = setup.outside.join("escaped");
    let command = format!("echo made > made.txt; echo x > '{}'", target.display());
    let llm = Script::new(vec![
        delegate(),
        bash(&command),
        say("coder done"),
        say("pm done"),
    ]);

    let (registry, id) = setup.start(&llm);
    let session = wait_until_done(&registry, &id).await;

    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    let requests = llm.requests();
    assert_eq!(requests.len(), 4, "PM, coder, coder, PM");
    for pm in [&requests[0], &requests[3]] {
        assert!(tool_names(pm).contains(&"delegate_to_agent".to_string()));
        assert!(!system_prompt(pm).contains("Your only tool is `bash`"));
    }
    for coder in [&requests[1], &requests[2]] {
        assert_eq!(tool_names(coder), ["bash"]);
        assert!(system_prompt(coder).contains("Your only tool is `bash`"));
    }
    let made = std::fs::read_to_string(setup.work.join("made.txt")).expect("bash ran");
    assert_eq!(made, "made\n");
    assert!(!target.exists(), "the coder's shell must be confined");
}

/// With `TCODE_MOCK_LLM=echo`, `task.run` with `coder_mode: micro` reports the
/// coder's mode, and the delegation, its `bash` call and its end carry a
/// `micro-` agent id on the event stream.
#[tokio::test]
async fn the_echo_mock_shows_a_micro_coder_in_the_event_stream() {
    let _env = EchoEnv::new().await;
    let setup = Setup::new(CODER_CARD);
    let registry = Arc::new(SessionRegistry::new());

    let reply = task_run(&setup, &registry, json!({"coder_mode": "micro"})).await;

    let result = &reply["result"];
    assert_eq!(result["coder_mode"], "micro", "{reply}");
    assert_eq!(result["mode"], "daily-driver", "{reply}");
    let id = result["session_id"].as_str().expect("a session id");
    let session = wait_until_done(&registry, id).await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    let events = registry.replay(id).expect("the session exists");
    let spawned = events.iter().find_map(|e| match &e.event {
        Event::AgentSpawned {
            agent, agent_id, ..
        } if agent == "python-engineer" => Some(agent_id.clone()),
        _ => None,
    });
    let coder_id = spawned.expect("the delegation was spawned");
    assert!(coder_id.starts_with("micro-"), "{coder_id}");
    let ran = events.iter().any(|e| {
        matches!(&e.event, Event::ToolFinished { agent_id, tool, success: true, .. }
            if agent_id == &coder_id && tool == "bash")
    });
    assert!(ran, "the coder's bash call is not on the stream");
    let done = events
        .iter()
        .any(|e| matches!(&e.event, Event::AgentDone { agent_id, .. } if agent_id == &coder_id));
    assert!(done, "the delegation's end is not on the stream");
}

/// #14140: under `echo-edit` with the request log, the coder's one `bash`
/// call changes the work tree, and a steer sent while it runs is in the PM's
/// next request, and in no request before it. One log line per model call.
#[tokio::test]
async fn echo_edit_edits_the_tree_and_records_the_steer() {
    use crate::task::mock_llm::{EDIT_FILE, EDIT_LINE, EditEchoLlmClient, wrap_with_request_log};
    const STEER: &str = "use tabs, from the steer";
    let setup = Setup::new(CODER_CARD);
    let log = setup.outside.join("mock-requests.jsonl");
    let llm = wrap_with_request_log(
        Arc::new(EditEchoLlmClient::with_wait_secs(3)),
        Some(log.clone()),
    );
    let registry = Arc::new(SessionRegistry::new());
    let id = registry
        .create("t".to_string(), None, ProjectBinding::None)
        .id;
    spawn_task_run(Arc::clone(&registry), llm, setup.params(&id)).expect("the run starts");

    let edited = setup.work.join(EDIT_FILE);
    let limit = Instant::now() + Duration::from_secs(30);
    while !edited.exists() {
        assert!(Instant::now() < limit, "the coder's bash never edited");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        registry.send(&id, STEER).expect("the session exists"),
        "queued"
    );
    let session = wait_until_done(&registry, &id).await;

    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    let text = std::fs::read_to_string(&edited).expect("the edit");
    assert_eq!(text, format!("{EDIT_LINE}\n"));
    let lines: Vec<Value> = std::fs::read_to_string(&log)
        .expect("the request log")
        .lines()
        .map(|l| serde_json::from_str(l).expect("each line is JSON"))
        .collect();
    let agents: Vec<&str> = lines.iter().filter_map(|l| l["agent"].as_str()).collect();
    assert_eq!(agents, ["pm", "coder", "coder", "pm"], "one line per call");
    let carries_steer = |line: &Value| {
        let messages = line["messages"].as_array().cloned().unwrap_or_default();
        messages
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == STEER)
    };
    assert!(carries_steer(&lines[3]), "{}", lines[3]);
    assert!(
        !lines[..3].iter().any(carries_steer),
        "steer before it was sent"
    );
    let tool_result = lines[3]["messages"]
        .as_array()
        .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
    assert!(
        tool_result,
        "the delegation's result is in the PM's request"
    );
}

/// An agent micro mode cannot honour is refused at delegation: the PM gets
/// the reason as the tool result and the coder's model is never called.
#[tokio::test]
async fn a_coder_micro_mode_cannot_honour_is_refused_to_the_pm() {
    let setup = Setup::new(&format!("{CODER_CARD}\ntcode_tools: [read_file]"));
    let llm = Script::new(vec![delegate(), say("pm saw the refusal")]);

    let (registry, id) = setup.start(&llm);
    let session = wait_until_done(&registry, &id).await;

    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    let requests = llm.requests();
    assert_eq!(requests.len(), 2, "the coder's model was called");
    let told = tool_results(&requests[1]);
    assert!(
        told.contains("cannot run as a micro coder") && told.contains("only `bash`"),
        "{told}"
    );
}

/// Cancelling the session while the coder's `bash` runs ends the run: the
/// command's result reaches no model and no further model call starts.
#[tokio::test]
async fn cancel_stops_a_micro_coder_mid_command() {
    let setup = Setup::new(CODER_CARD);
    let llm = Script::new(vec![
        delegate(),
        bash("touch started; sleep 2"),
        say("coder done"),
        say("pm done"),
    ]);

    let (registry, id) = setup.start(&llm);
    let limit = Instant::now() + Duration::from_secs(30);
    while !setup.work.join("started").exists() {
        assert!(Instant::now() < limit, "the coder's bash never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(registry.request_cancel(&id).expect("the session exists"));
    let session = wait_until_done(&registry, &id).await;

    assert_eq!(session.status, SessionStatus::Cancelled, "{session:?}");
    assert_eq!(llm.requests().len(), 2, "a model call started after cancel");
}

/// `coder_mode` other than `micro`, a solo run and a projectless one are
/// refused before any session starts; no value delegates as before.
#[tokio::test]
async fn task_run_refuses_a_coder_mode_it_cannot_honour() {
    let setup = Setup::new(CODER_CARD);
    let bound = setup.binding();
    assert_eq!(parse_request(None, false, &bound), Ok(false));
    assert_eq!(parse_request(Some("micro"), false, &bound), Ok(true));
    for (mode, solo, binding, reason) in [
        ("parity", false, &bound, "not supported"),
        ("micro", true, &bound, "delegates"),
        ("micro", false, &ProjectBinding::None, "project"),
    ] {
        let refused = parse_request(Some(mode), solo, binding).expect_err(mode);
        assert!(refused.contains(reason), "{refused}");
    }

    let _env = EchoEnv::new().await;
    let registry = Arc::new(SessionRegistry::new());
    for fields in [
        json!({"coder_mode": "parity"}),
        json!({"coder_mode": "micro", "no_delegate": true}),
        json!({"coder_mode": "micro", "mode": "micro"}),
    ] {
        let refused = task_run(&setup, &registry, fields).await;
        assert_eq!(refused["error"]["code"], -32003, "{refused}");
    }
    assert!(registry.list().is_empty(), "a session was started");
}

/// `TCODE_MOCK_LLM=echo` and no `TRUSTY_CODE_MODE` for one test.
struct EchoEnv {
    _mock: tokio::sync::MutexGuard<'static, ()>,
    _mode: tokio::sync::MutexGuard<'static, ()>,
}

impl EchoEnv {
    async fn new() -> Self {
        let env = Self {
            _mock: MOCK_LLM_ENV_LOCK.lock().await,
            _mode: MODE_ENV_LOCK.lock().await,
        };
        // SAFETY: test-only env mutation; serialized by both locks above.
        unsafe {
            std::env::set_var(MOCK_LLM_ENV, MOCK_LLM_ECHO);
            std::env::remove_var(MODE_ENV_VAR);
        }
        env
    }
}

impl Drop for EchoEnv {
    fn drop(&mut self) {
        // SAFETY: test-only env mutation; both locks are still held.
        unsafe { std::env::remove_var(MOCK_LLM_ENV) };
    }
}

/// One `task.run` call for the agent `pm`, as the JSON-RPC response.
async fn task_run(setup: &Setup, registry: &Arc<SessionRegistry>, fields: Value) -> Value {
    let mut params = json!({"task_description": "say hi", "agent_name": "pm"});
    for (key, value) in fields.as_object().expect("an object") {
        params[key] = value.clone();
    }
    let mut router = Router::new();
    crate::task::protocol::register(
        &mut router,
        Arc::clone(registry),
        setup.binding(),
        setup.agents.clone(),
        crate::workstreams::test_shared_store().await,
    );
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let request = Request {
        jsonrpc: Some("2.0".to_string()),
        id: Some(json!(1)),
        method: "task.run".to_string(),
        params: Some(params),
    };
    let response = router.dispatch(request, &ConnectionContext::new(tx)).await;
    serde_json::to_value(response).expect("a response serialises")
}
