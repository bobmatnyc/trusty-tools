//! Tests for micro mode through `spawn_task_run` and `task.run` (#13775).
//!
//! Why: the mode is a set of promises about one run, so the tests start the run
//! the way the daemon does and look at the requests it sent.
//! What: [`Setup`] is one project on disk, [`Script`] replays model replies and
//! keeps every request, and [`Setup::run`] drives one run to its end.
//! Test: each function is its own test case.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::agent_loop::telemetry;
use crate::binding::ProjectBinding;
use crate::jsonrpc::{ConnectionContext, Request, Router};
use crate::llm::{ChatRequest, ChatResponse, InferenceAdapter, InferenceError};
use crate::mode::{HarnessMode, MODE_ENV_LOCK, MODE_ENV_VAR};
use crate::permissions::PermissionMode;
use crate::session::{Session, SessionRegistry, SessionStatus};
use crate::task::mock_llm::{MOCK_LLM_ECHO, MOCK_LLM_ENV, MOCK_LLM_ENV_LOCK};
use crate::task::{TaskRunParams, spawn_task_run};

/// The meter, dropped turns, compaction, overflow and endings.
#[path = "micro_context_tests.rs"]
mod context;

/// A tm-managed session id, as `TM_MANAGED_SESSION_ID` carries it.
const MANAGED: &str = "0b8f6a52-1c3d-4e5f-8a9b-0c1d2e3f4a5b";
/// The refusal the stub `tm` answers a `Bash` call with.
const TM_REASON: &str = "stub tm refuses this command";
/// A card whose model caches, with no rules of its own.
const PLAIN_CARD: &str = "model: anthropic/claude-sonnet-4-5";

/// The mode a user gets by asking for `micro`.
fn micro() -> HarnessMode {
    HarnessMode::parse_lenient("micro").unwrap_or_default()
}

/// A project, a directory beside it, an agents directory and a place for `tm`.
struct Setup {
    _base: TempDir,
    work: PathBuf,
    binding: ProjectBinding,
    outside: PathBuf,
    agents: PathBuf,
    tm: PathBuf,
}

impl Setup {
    /// `card` is the frontmatter of the agent `worker`, beside its name.
    fn new(card: &str) -> Self {
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().canonicalize().expect("canonical tempdir");
        let dir = |name: &str| {
            let path = root.join(name);
            std::fs::create_dir(&path).expect("create a fixture directory");
            path
        };
        let work = dir("work");
        let setup = Self {
            binding: ProjectBinding::resolve(Some(work.clone())).expect("bind the project"),
            work,
            outside: dir("outside"),
            agents: dir("agents"),
            tm: dir("tm"),
            _base: base,
        };
        for (name, front) in [("worker", card), ("pm", PLAIN_CARD)] {
            std::fs::write(
                setup.agents.join(format!("{name}.md")),
                format!("---\nname: {name}\n{front}\n---\n\nCARD BODY of {name}.\n"),
            )
            .expect("write an agent card");
        }
        setup
    }

    /// One run of `worker` in `mode`, with every optional input unset.
    fn params(&self, session_id: &str, mode: HarnessMode) -> TaskRunParams {
        TaskRunParams {
            session_id: session_id.to_string(),
            task: "do the task".to_string(),
            agent_name: "worker".to_string(),
            binding: self.binding.clone(),
            agents_dir: self.agents.clone(),
            model_override: None,
            engineer_provider: None,
            pm_model: None,
            max_turns: None,
            mode,
            deadline_secs: None,
            telemetry_data_dir: Some(telemetry::test_temp_dir("micro")),
            permission_broker: None,
            permission_mode: PermissionMode::Default,
            managed_session_id: None,
            pm_guard_path: None,
            no_delegate: false,
            micro_coder: false,
        }
    }

    /// Drive one run on a new session to its end.
    async fn run(
        &self,
        llm: &Arc<Script>,
        mode: HarnessMode,
        change: impl FnOnce(&mut TaskRunParams),
    ) -> Session {
        let registry = Arc::new(SessionRegistry::new());
        let id = registry
            .create("t".to_string(), None, ProjectBinding::None)
            .id;
        self.run_on(&registry, &id, llm, mode, change).await
    }

    /// Drive one run on the session `id` to its end.
    async fn run_on(
        &self,
        registry: &Arc<SessionRegistry>,
        id: &str,
        llm: &Arc<Script>,
        mode: HarnessMode,
        change: impl FnOnce(&mut TaskRunParams),
    ) -> Session {
        let mut params = self.params(id, mode);
        change(&mut params);
        let adapter: Arc<dyn InferenceAdapter> = llm.clone();
        spawn_task_run(Arc::clone(registry), adapter, params).expect("the run starts");
        wait_until_done(registry, id).await
    }

    /// A stub `tm` that records every payload and refuses `Bash`.
    fn install_refusing_tm(&self) {
        let d = self.tm.display();
        let deny = json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": TM_REASON,
        }});
        let script = format!(
            "#!/bin/sh\n\
             p=$(/bin/cat)\n\
             printf '%s\\n' \"$p\" >> '{d}/payloads'\n\
             case \"$p\" in\n\
             *'\"tool_name\":\"Bash\"'*) printf '%s' '{deny}' ;;\n\
             esac\n"
        );
        trusty_common::exec_stub::write_executable(&self.tm.join("tm"), script)
            .expect("install the stub tm");
    }

    /// The `Bash` payloads the stub `tm` received since the last call.
    fn take_bash_payloads(&self) -> Vec<Value> {
        let path = self.tm.join("payloads");
        let text = std::fs::read_to_string(&path).expect("tm was asked");
        std::fs::remove_file(&path).expect("forget the payloads");
        text.lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("a payload is JSON"))
            .filter(|payload| payload["tool_name"] == "Bash")
            .collect()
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

/// Replays replies in order, then repeats the last one.
struct Script {
    replies: Vec<Value>,
    delay: Duration,
    seen: Mutex<Vec<ChatRequest>>,
}

impl Script {
    fn new(replies: Vec<Value>) -> Arc<Self> {
        Self::slow(replies, Duration::ZERO)
    }

    fn slow(replies: Vec<Value>, delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            replies,
            delay,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.seen.lock().expect("requests lock").clone()
    }

    /// The system message of the first request.
    fn system_prompt(&self) -> String {
        self.requests()[0]
            .messages
            .iter()
            .find(|m| m.role == "system")
            .and_then(|m| m.content.clone())
            .expect("a system message")
    }

    /// Every tool result the model was sent, joined.
    fn tool_results(&self) -> String {
        let requests = self.requests();
        let last = requests.last().expect("a request");
        last.messages
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[async_trait]
impl InferenceAdapter for Script {
    crate::llm::mock_adapter_identity!("mock-micro-script");

    async fn chat(&self, req: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let turn = {
            let mut seen = self.seen.lock().expect("requests lock");
            seen.push(req.clone());
            seen.len() - 1
        };
        tokio::time::sleep(self.delay).await;
        let reply = self.replies.get(turn).or(self.replies.last());
        serde_json::from_value(reply.expect("a reply").clone())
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

/// Why the run failed, as `session.status` reports it.
fn failure(session: &Session) -> String {
    assert_eq!(session.status, SessionStatus::Failed, "{session:?}");
    let result = session.result.as_ref().expect("a result");
    result.summary.clone().unwrap_or_default()
}

/// A run asked to delegate still gets `bash` alone, may use it, and ends on a
/// plain reply.
#[tokio::test]
async fn a_micro_run_has_bash_only_and_ends_on_a_plain_reply() {
    let setup = Setup::new(PLAIN_CARD);
    let llm = Script::new(vec![bash("echo made > made.txt"), say("All done.")]);

    let session = setup.run(&llm, micro(), |p| p.no_delegate = false).await;

    let requests = llm.requests();
    for request in &requests {
        assert_eq!(tool_names(request), ["bash"]);
    }
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    assert_eq!(requests.len(), 2, "the plain reply ends the run");
    let made = std::fs::read_to_string(setup.work.join("made.txt")).expect("bash ran");
    assert_eq!(made, "made\n");
}

/// The one tool is the sandboxed one. The same command writes outside the
/// project in normal mode, so the sandbox is what stops it.
#[tokio::test]
async fn micro_bash_cannot_write_outside_the_project() {
    let setup = Setup::new(PLAIN_CARD);
    let target = setup.outside.join("escaped");
    let command = format!("echo x > inside; echo x > '{}'", target.display());
    let script = || Script::new(vec![bash(&command), say("done")]);

    setup.run(&script(), micro(), |_| ()).await;
    assert!(setup.work.join("inside").exists(), "bash ran");
    assert!(!target.exists(), "micro mode must confine the write");

    setup
        .run(&script(), HarnessMode::DailyDriver, |p| {
            p.no_delegate = true
        })
        .await;
    assert!(target.exists(), "control: the target is writable");
}

/// The prompt states the few facts the agent needs and nothing else.
#[tokio::test]
async fn the_micro_prompt_is_short_and_complete() {
    const RULES: &str = "PROJECT RULES TEXT";
    let setup = Setup::new(PLAIN_CARD);
    let llm = Script::new(vec![say("done")]);
    setup.run(&llm, micro(), |_| ()).await;
    let without_rules = llm.system_prompt();

    std::fs::write(setup.work.join("CLAUDE.md"), RULES).expect("write CLAUDE.md");
    let llm = Script::new(vec![say("done")]);
    setup.run(&llm, micro(), |_| ()).await;
    let prompt = llm.system_prompt();

    let root = setup.work.display().to_string();
    for needed in [
        root.as_str(),
        "`bash`",
        "$TMPDIR",
        "mktemp",
        "Do not commit",
        "CLAUDE.md",
    ] {
        assert!(prompt.contains(needed), "{needed:?} is missing: {prompt}");
    }
    for unwanted in [RULES, "CARD BODY", "finish_task", "delegate"] {
        assert!(!prompt.contains(unwanted), "{unwanted:?} is in: {prompt}");
    }
    assert!(
        prompt.len() - root.len() * 3 < 1500,
        "{} bytes",
        prompt.len()
    );
    assert!(!without_rules.contains("CLAUDE.md"), "{without_rules}");
}

/// tm judges a micro call as it judges the delegated writer of normal mode:
/// the same fields, the agent's own name, and an id that is not the top-level
/// agent's. Its refusal stops the command in both.
#[tokio::test]
async fn tm_sees_a_micro_call_as_a_delegated_writers() {
    let setup = Setup::new(PLAIN_CARD);
    setup.install_refusing_tm();
    let managed = |p: &mut TaskRunParams| {
        p.managed_session_id = Some(MANAGED.to_string());
        p.pm_guard_path = Some(setup.tm.clone().into_os_string());
    };
    let write = bash("echo x > written");

    let delegate = call(
        "delegate_to_agent",
        json!({"agent_name": "worker", "task": "write it"}),
    );
    let normal = Script::new(vec![delegate, write.clone(), say("stopped")]);
    setup
        .run(&normal, HarnessMode::DailyDriver, |p| {
            managed(p);
            p.agent_name = "pm".to_string();
        })
        .await;
    let delegated = setup.take_bash_payloads();
    assert_eq!(
        delegated.len(),
        1,
        "control: the delegated writer is judged"
    );

    let llm = Script::new(vec![write, say("stopped")]);
    let session = setup.run(&llm, micro(), managed).await;
    let own = setup.take_bash_payloads();

    assert_eq!(own.len(), 1);
    let (own, delegated) = (&own[0], &delegated[0]);
    let id = own["agent_id"].as_str().unwrap_or_default();
    assert!(!id.is_empty(), "no agent identity: {own}");
    assert_ne!(id, format!("pm-{}", session.id), "the top-level identity");
    let fields = |v: &Value| -> BTreeSet<String> {
        let object = v.as_object().expect("an object");
        object.keys().cloned().collect()
    };
    assert_eq!(fields(own), fields(delegated));
    for field in ["agent_type", "session_id", "tool_name", "tool_input", "cwd"] {
        assert_eq!(own[field], delegated[field], "{field}");
    }
    assert!(!setup.work.join("written").exists(), "the command ran");
    assert!(llm.tool_results().contains(TM_REASON));
}

/// With no `tm` to ask, a managed micro run refuses the command.
#[tokio::test]
async fn an_absent_tm_refuses_a_micro_command() {
    let setup = Setup::new(PLAIN_CARD);
    let llm = Script::new(vec![bash("echo x > written"), say("stopped")]);

    setup
        .run(&llm, micro(), |p| {
            p.managed_session_id = Some(MANAGED.to_string());
            p.pm_guard_path = Some(setup.tm.clone().into_os_string());
        })
        .await;

    assert_eq!(tool_names(&llm.requests()[0]), ["bash"]);
    assert!(!setup.work.join("written").exists(), "the command ran");
    let results = llm.tool_results();
    assert!(
        results.contains(crate::permissions::pm_guard::FAIL_CLOSED_PREFIX),
        "{results}"
    );
}

/// The turn cap is 40, and an explicit cap replaces it in both directions.
#[tokio::test]
async fn a_micro_run_stops_at_its_turn_cap() {
    let setup = Setup::new(PLAIN_CARD);
    for (max_turns, expected) in [(None, 40), (Some(3), 3), (Some(45), 45)] {
        let llm = Script::new(vec![call("no_such_tool", json!({}))]);
        let session = setup.run(&llm, micro(), |p| p.max_turns = max_turns).await;
        assert_eq!(session.status, SessionStatus::TurnCapExceeded);
        assert_eq!(llm.requests().len(), expected, "{max_turns:?}");
        assert_eq!(tool_names(&llm.requests()[0]), ["bash"]);
    }
}

/// The run's deadline stops a micro run that is waiting for the model.
#[tokio::test]
async fn a_micro_run_stops_at_its_deadline() {
    let setup = Setup::new(PLAIN_CARD);
    let llm = Script::slow(vec![say("too late")], Duration::from_secs(30));
    let session = setup
        .run(&llm, micro(), |p| p.deadline_secs = Some(1))
        .await;
    assert_eq!(session.status, SessionStatus::DeadlineExceeded);
    assert_eq!(tool_names(&llm.requests()[0]), ["bash"]);
}

/// An agent that has no `bash`, or whose rules name other tools, is refused
/// before any model call.
#[tokio::test]
async fn an_agent_micro_mode_cannot_honour_is_refused() {
    for (rules, reason) in [
        ("tcode_tools: [read_file]", "`bash`"),
        ("permissions:\n  bash: deny", "`bash`"),
        ("permissions:\n  write_file: ask", "`write_file`"),
        ("permissions:\n  bash: allow\n  \"*\": deny", "`*`"),
    ] {
        let setup = Setup::new(&format!("{PLAIN_CARD}\n{rules}"));
        let llm = Script::new(vec![say("done")]);
        let session = setup.run(&llm, micro(), |_| ()).await;
        assert_eq!(llm.requests().len(), 0, "{rules}: the model was called");
        let failure = failure(&session);
        assert!(failure.contains("micro mode"), "{rules}: {failure}");
        assert!(failure.contains(reason), "{rules}: {failure}");
    }
}

/// A rule about `bash` itself is accepted and applies.
#[tokio::test]
async fn a_bash_rule_applies_in_micro_mode() {
    let setup = Setup::new(&format!(
        "{PLAIN_CARD}\npermissions:\n  bash:\n    \"rm *\": deny"
    ));
    std::fs::write(setup.work.join("keep"), "x").expect("write a file");
    let llm = Script::new(vec![bash("rm keep"), bash("echo x > made"), say("done")]);

    let session = setup.run(&llm, micro(), |_| ()).await;

    assert_eq!(tool_names(&llm.requests()[0]), ["bash"]);
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    assert!(setup.work.join("keep").exists(), "the rule was ignored");
    assert!(setup.work.join("made").exists(), "other commands still run");
}

/// With no work root there is no sandbox, so the run fails before the model
/// is called.
#[tokio::test]
async fn a_sandbox_that_cannot_be_set_up_fails_the_run() {
    let setup = Setup::new(PLAIN_CARD);
    let llm = Script::new(vec![say("done")]);
    let session = setup
        .run(&llm, micro(), |_| {
            std::fs::remove_dir(&setup.work).expect("remove the project");
        })
        .await;
    assert_eq!(llm.requests().len(), 0, "the model was called");
    let failure = failure(&session);
    assert!(failure.contains("sandbox"), "{failure}");
}

/// A second run on a session continues the conversation with the same prompt
/// and the same confinement. Its temp directory, turn cap and deadline are its
/// own.
#[tokio::test]
async fn a_second_micro_run_continues_the_session() {
    let setup = Setup::new(PLAIN_CARD);
    let target = setup.outside.join("escaped");
    let registry = Arc::new(SessionRegistry::new());
    let id = registry
        .create("t".to_string(), None, ProjectBinding::None)
        .id;
    let two_turns = |p: &mut TaskRunParams| p.max_turns = Some(2);

    let first = Script::new(vec![
        bash("echo one > kept; echo $TMPDIR > tmp1"),
        say("first done"),
    ]);
    let session = setup
        .run_on(&registry, &id, &first, micro(), two_turns)
        .await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");

    let second = Script::new(vec![
        bash(&format!(
            "cat kept; echo $TMPDIR > tmp2; echo x > '{}'",
            target.display()
        )),
        say("second done"),
    ]);
    let session = setup
        .run_on(&registry, &id, &second, micro(), two_turns)
        .await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");

    for request in second.requests() {
        assert_eq!(tool_names(&request), ["bash"]);
    }
    assert_eq!(second.system_prompt(), first.system_prompt());
    let history = &second.requests()[0].messages;
    assert!(
        history
            .iter()
            .any(|m| m.content.as_deref() == Some("first done")),
        "the first run's reply is missing: {history:?}"
    );
    assert!(second.tool_results().contains("one"), "bash ran again");
    assert!(!target.exists(), "the second run must be confined too");
    let read = |name: &str| {
        let text = std::fs::read_to_string(setup.work.join(name)).expect("bash wrote it");
        text.trim().to_string()
    };
    let (tmp1, tmp2) = (read("tmp1"), read("tmp2"));
    assert_ne!(tmp1, tmp2, "each run has its own temp directory");
    assert!(!second.system_prompt().contains(&tmp1), "a stale temp path");

    let third = Script::slow(vec![say("too late")], Duration::from_secs(30));
    let session = setup
        .run_on(&registry, &id, &third, micro(), |p| {
            p.deadline_secs = Some(1);
        })
        .await;
    assert_eq!(session.status, SessionStatus::DeadlineExceeded);
}

/// Micro requests carry the cache markers of the daily-driver mode.
#[tokio::test]
async fn micro_requests_are_cached_like_daily_driver_ones() {
    let setup = Setup::new(PLAIN_CARD);
    let marks = |request: &ChatRequest| -> (Vec<bool>, bool) {
        let messages = &request.messages;
        let tools = request.tools.as_deref().unwrap_or_default();
        (
            messages.iter().map(|m| m.cache_control.is_some()).collect(),
            tools
                .last()
                .is_some_and(|t| t.function.cache_control.is_some()),
        )
    };
    let daily = Script::new(vec![say("done")]);
    setup.run(&daily, HarnessMode::DailyDriver, |_| ()).await;
    let llm = Script::new(vec![say("done")]);
    setup.run(&llm, micro(), |_| ()).await;

    let own = &llm.requests()[0];
    assert_eq!(tool_names(own), ["bash"]);
    assert_eq!(marks(own), (vec![true, true], true));
    assert_eq!(marks(own), marks(&daily.requests()[0]));
}

/// No turn count rewrites a micro run's history: every request starts with the
/// whole of the one before it.
#[tokio::test]
async fn micro_history_only_grows() {
    const CALLS: usize = 20;
    let setup = Setup::new(PLAIN_CARD);
    let mut replies = vec![call("no_such_tool", json!({})); CALLS];
    replies.push(say("done"));
    let llm = Script::new(replies);

    let session = setup.run(&llm, micro(), |_| ()).await;

    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    assert_eq!(tool_names(&llm.requests()[0]), ["bash"]);
    let histories: Vec<Vec<(String, Option<String>)>> = llm
        .requests()
        .iter()
        .map(|r| {
            let messages = r.messages.iter();
            messages
                .map(|m| (m.role.clone(), m.content.clone()))
                .collect()
        })
        .collect();
    assert_eq!(histories.len(), CALLS + 1);
    for (turn, pair) in histories.windows(2).enumerate() {
        assert!(pair[1].starts_with(&pair[0]), "turn {turn} lost history");
        assert_eq!(pair[1].len(), pair[0].len() + 2, "turn {turn}");
    }
}

/// `TRUSTY_CODE_MODE` and the echo model for one test, removed on drop.
struct TaskRunEnv {
    _mock: tokio::sync::MutexGuard<'static, ()>,
    _mode: tokio::sync::MutexGuard<'static, ()>,
}

impl TaskRunEnv {
    async fn new(mode: Option<&str>) -> Self {
        let env = Self {
            _mock: MOCK_LLM_ENV_LOCK.lock().await,
            _mode: MODE_ENV_LOCK.lock().await,
        };
        // SAFETY: test-only env mutation; serialized by both locks above.
        unsafe {
            std::env::set_var(MOCK_LLM_ENV, MOCK_LLM_ECHO);
            match mode {
                Some(mode) => std::env::set_var(MODE_ENV_VAR, mode),
                None => std::env::remove_var(MODE_ENV_VAR),
            }
        }
        env
    }
}

impl Drop for TaskRunEnv {
    fn drop(&mut self) {
        // SAFETY: test-only env mutation; both locks are still held.
        unsafe {
            std::env::remove_var(MOCK_LLM_ENV);
            std::env::remove_var(MODE_ENV_VAR);
        }
    }
}

/// One `task.run` call for the agent `worker`, as the JSON-RPC response.
async fn task_run(setup: &Setup, registry: &Arc<SessionRegistry>, fields: Value) -> Value {
    let mut params = json!({"task_description": "say hi", "agent_name": "worker"});
    for (key, value) in fields.as_object().expect("an object") {
        params[key] = value.clone();
    }
    let mut router = Router::new();
    crate::task::protocol::register(
        &mut router,
        Arc::clone(registry),
        setup.binding.clone(),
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

/// Asking for micro while the environment forces another mode is an error, and
/// nothing is started.
#[tokio::test]
async fn a_micro_request_that_would_run_another_mode_is_refused() {
    let _env = TaskRunEnv::new(Some("parity")).await;
    let setup = Setup::new(PLAIN_CARD);
    let registry = Arc::new(SessionRegistry::new());

    let refused = task_run(&setup, &registry, json!({"mode": "micro"})).await;

    assert_eq!(refused["error"]["code"], -32003, "{refused}");
    let message = refused["error"]["message"].to_string();
    assert!(
        message.contains("micro") && message.contains("parity"),
        "{message}"
    );
    assert!(registry.list().is_empty(), "a session was started");
}

/// `task.run` reports micro, records the session as solo, and keeps the session
/// in that mode.
#[tokio::test]
async fn a_session_cannot_enter_or_leave_micro_mode() {
    let _env = TaskRunEnv::new(None).await;
    let setup = Setup::new(PLAIN_CARD);
    let registry = Arc::new(SessionRegistry::new());

    let first = task_run(&setup, &registry, json!({"mode": "micro"})).await;
    assert_eq!(first["result"]["mode"], "micro", "{first}");
    let id = first["result"]["session_id"].as_str().expect("an id");
    let session = wait_until_done(&registry, id).await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    assert!(session.no_delegate, "a micro session is solo");

    for leave in [
        json!({"mode": "daily-driver", "session_id": id}),
        json!({"session_id": id}),
    ] {
        let refused = task_run(&setup, &registry, leave).await;
        assert_eq!(refused["error"]["code"], -32003, "{refused}");
    }
    assert_eq!(
        registry.status(id).expect("the session").mode,
        Some(micro())
    );

    let again = json!({"mode": "micro", "session_id": id});
    let resumed = task_run(&setup, &registry, again).await;
    assert_eq!(resumed["result"]["mode"], "micro", "{resumed}");
    wait_until_done(&registry, id).await;

    let daily = json!({"mode": "daily-driver", "no_delegate": true});
    let other = task_run(&setup, &registry, daily).await;
    let id = other["result"]["session_id"].as_str().expect("an id");
    wait_until_done(&registry, id).await;
    let enter = json!({"mode": "micro", "session_id": id});
    let refused = task_run(&setup, &registry, enter).await;
    assert_eq!(refused["error"]["code"], -32003, "{refused}");
}

/// What a micro run cannot honour is refused by `task.run` itself, and nothing
/// is started.
#[tokio::test]
async fn task_run_refuses_what_micro_mode_cannot_honour() {
    let _env = TaskRunEnv::new(None).await;
    let registry = Arc::new(SessionRegistry::new());

    let other_rules = Setup::new(&format!("{PLAIN_CARD}\npermissions:\n  write_file: ask"));
    let no_root = Setup::new(PLAIN_CARD);
    std::fs::remove_dir(&no_root.work).expect("remove the project");
    let mut projectless = Setup::new(PLAIN_CARD);
    projectless.binding = ProjectBinding::None;

    for (setup, reason) in [
        (other_rules, "`write_file`"),
        (no_root, "sandbox"),
        (projectless, "project"),
    ] {
        let refused = task_run(&setup, &registry, json!({"mode": "micro"})).await;
        assert_eq!(refused["error"]["code"], -32003, "{refused}");
        let message = refused["error"]["message"].to_string();
        assert!(message.contains("micro mode"), "{message}");
        assert!(message.contains(reason), "{message}");
    }
    assert!(registry.list().is_empty(), "a session was started");
}

/// Set in a test process that [`child_home`] started.
const CHILD_ENV: &str = "TCODE_TEST_MICRO_HOME_CHILD";

/// Runs `test` again in a child process whose `HOME` is `home` below a new temp
/// directory, and requires that it passed; returns `None` then. In the child it
/// returns that `HOME`.
///
/// Why: the variable belongs to the whole process, so changing it here would
/// reach other tests. The directory holds `project` inside `up/home` and a plain `file`.
fn child_home(test: &str, home: &str) -> Option<PathBuf> {
    if std::env::var_os(CHILD_ENV).is_some() {
        return std::env::var_os("HOME").map(PathBuf::from);
    }
    let owner = tempfile::tempdir().expect("temp dir");
    let base = owner.path().canonicalize().expect("resolve the temp dir");
    std::fs::create_dir_all(base.join("up/home").join("project")).expect("create a home");
    std::fs::write(base.join("file"), "").expect("write a file");
    let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", &format!("task::micro_tests::{test}")])
        .env(CHILD_ENV, "1")
        .env("HOME", base.join(home))
        .output()
        .expect("run the child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "child test failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    None
}

/// Spellings of the directories that hold `home`, which is `<base>/up/home`:
/// itself, the two above it, and links to them.
fn roots_holding(home: &Path) -> Vec<PathBuf> {
    let up = home.parent().expect("a directory above home");
    let base = up.parent().expect("a directory above that");
    let (home_link, up_link) = (base.join("home-link"), base.join("up-link"));
    std::os::unix::fs::symlink(home, &home_link).expect("link to home");
    std::os::unix::fs::symlink(up, &up_link).expect("link above home");
    let mut roots = vec![
        home.to_path_buf(),
        up.to_path_buf(),
        base.to_path_buf(),
        home_link,
        up_link,
        home.join("project/.."),
        PathBuf::from(format!("{}/", home.display())),
    ];
    // Another spelling of home only where case does not matter, as on a default
    // macOS volume.
    let shouted = up.join("HOME");
    if shouted.is_dir() {
        roots.push(shouted);
    }
    roots
}

/// `task.run` refuses a project that is the home directory or holds it, however
/// it is spelled. Without a session there is no run, so no model call.
#[tokio::test]
async fn task_run_refuses_a_project_that_holds_the_home_directory() {
    let test = "task_run_refuses_a_project_that_holds_the_home_directory";
    let Some(home) = child_home(test, "up/home") else {
        return;
    };
    let _env = TaskRunEnv::new(None).await;
    let mut setup = Setup::new(PLAIN_CARD);
    let registry = Arc::new(SessionRegistry::new());
    let refuses = |refused: Value, root: &Path| {
        let root = root.display();
        assert_eq!(refused["error"]["code"], -32003, "{root}: {refused}");
        let message = refused["error"]["message"].to_string();
        for part in ["micro mode", "home directory"] {
            assert!(message.contains(part), "{root}: {message}");
        }
        assert!(registry.list().is_empty(), "{root}: a session was started");
    };
    for root in roots_holding(&home) {
        let params = json!({"mode": "micro", "project": root});
        refuses(task_run(&setup, &registry, params).await, &root);
    }

    // The daemon's own project, with none in the request.
    setup.binding = ProjectBinding::resolve(Some(home.clone())).expect("bind home");
    let refused = task_run(&setup, &registry, json!({"mode": "micro"})).await;
    refuses(refused, &home);
}

/// `task.run` refuses the root of the file system, wherever home is. Without a
/// session there is no run, so no model call.
#[tokio::test]
async fn task_run_refuses_the_root_of_the_file_system() {
    let _env = TaskRunEnv::new(None).await;
    let setup = Setup::new(PLAIN_CARD);
    let registry = Arc::new(SessionRegistry::new());
    let link = setup.outside.join("link");
    std::os::unix::fs::symlink("/", &link).expect("link to the root");
    for root in [Path::new("/"), Path::new("/usr/.."), link.as_path()] {
        let params = json!({"mode": "micro", "project": root});
        let refused = task_run(&setup, &registry, params).await;
        assert_eq!(refused["error"]["code"], -32003, "{refused}");
        let message = refused["error"]["message"].to_string();
        assert!(message.contains("root of the file system"), "{message}");
        assert!(registry.list().is_empty(), "a session was started");
    }
}

/// The run itself refuses the same roots, as they are spelled, before the model
/// is called.
#[tokio::test]
async fn a_run_started_on_a_root_that_holds_home_never_calls_the_model() {
    let test = "a_run_started_on_a_root_that_holds_home_never_calls_the_model";
    let Some(home) = child_home(test, "up/home") else {
        return;
    };
    let mut setup = Setup::new(PLAIN_CARD);
    let mut cases: Vec<(PathBuf, &str)> = roots_holding(&home)
        .into_iter()
        .map(|root| (root, "home directory"))
        .collect();
    // Last: a run that is not refused reads every file of its root.
    cases.push((PathBuf::from("/"), "root of the file system"));
    for (root, reason) in cases {
        setup.binding = ProjectBinding::Directory(root.clone());
        let llm = Script::new(vec![say("done")]);
        let session = setup.run(&llm, micro(), |_| ()).await;
        let root = root.display();
        assert_eq!(llm.requests().len(), 0, "{root}: the model was called");
        let failure = failure(&session);
        assert!(failure.contains("micro mode"), "{root}: {failure}");
        assert!(failure.contains(reason), "{root}: {failure}");
    }
}

/// When `HOME` does not resolve, nobody can tell what the project holds, so an
/// ordinary project is refused too, by `task.run` and by the run itself.
#[tokio::test]
async fn an_unknown_home_directory_refuses_every_micro_run() {
    let test = "an_unknown_home_directory_refuses_every_micro_run";
    // Below a plain file, so nothing can create it.
    if child_home(test, "file/home").is_none() {
        return;
    }
    let _env = TaskRunEnv::new(None).await;
    let setup = Setup::new(PLAIN_CARD);

    let llm = Script::new(vec![say("done")]);
    let session = setup.run(&llm, micro(), |_| ()).await;
    assert_eq!(llm.requests().len(), 0, "the model was called");
    let failure = failure(&session);
    assert!(
        failure.contains("cannot determine the home directory"),
        "{failure}"
    );

    let registry = Arc::new(SessionRegistry::new());
    let refused = task_run(&setup, &registry, json!({"mode": "micro"})).await;
    assert_eq!(refused["error"]["code"], -32003, "{refused}");
    let message = refused["error"]["message"].to_string();
    assert!(
        message.contains("cannot determine the home directory"),
        "{message}"
    );
    assert!(registry.list().is_empty(), "a session was started");
}

/// Control: a project below home runs, also beside a link to home, and another
/// mode still runs in home itself.
#[tokio::test]
async fn a_project_below_home_still_runs() {
    let test = "a_project_below_home_still_runs";
    let Some(home) = child_home(test, "up/home") else {
        return;
    };
    let project = home.join("project");
    std::os::unix::fs::symlink(&home, project.join("home")).expect("link to home");
    let mut setup = Setup::new(PLAIN_CARD);
    setup.binding = ProjectBinding::Directory(project.clone());
    let llm = Script::new(vec![bash("echo made > made.txt"), say("done")]);
    let session = setup.run(&llm, micro(), |_| ()).await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
    assert!(project.join("made.txt").exists(), "bash ran");

    setup.binding = ProjectBinding::Directory(home);
    let llm = Script::new(vec![say("done")]);
    let session = setup.run(&llm, HarnessMode::DailyDriver, |_| ()).await;
    assert_eq!(session.status, SessionStatus::Finished, "{session:?}");
}

/// A second request that names no project stays on the session's own project,
/// even when the daemon itself has none.
#[tokio::test]
async fn a_second_micro_request_keeps_the_sessions_project() {
    let _env = TaskRunEnv::new(None).await;
    let mut setup = Setup::new(PLAIN_CARD);
    setup.binding = ProjectBinding::None;
    let registry = Arc::new(SessionRegistry::new());

    let first = json!({"mode": "micro", "project": setup.work});
    let first = task_run(&setup, &registry, first).await;
    assert_eq!(first["result"]["mode"], "micro", "{first}");
    let id = first["result"]["session_id"].as_str().expect("an id");
    wait_until_done(&registry, id).await;

    let second = json!({"mode": "micro", "session_id": id});
    let second = task_run(&setup, &registry, second).await;
    assert_eq!(
        second["result"]["binding"], first["result"]["binding"],
        "{second}"
    );
    wait_until_done(&registry, id).await;
}

/// Control: a session may still change between the other two modes.
#[tokio::test]
async fn a_session_may_still_change_between_the_other_modes() {
    let _env = TaskRunEnv::new(None).await;
    let setup = Setup::new(PLAIN_CARD);
    let registry = Arc::new(SessionRegistry::new());
    let solo = |mode: &str| json!({"mode": mode, "no_delegate": true});
    let daily = task_run(&setup, &registry, solo("daily-driver")).await;
    let id = daily["result"]["session_id"].as_str().expect("an id");
    wait_until_done(&registry, id).await;
    let mut parity = solo("parity");
    parity["session_id"] = json!(id);
    let changed = task_run(&setup, &registry, parity).await;
    assert_eq!(changed["result"]["mode"], "parity", "{changed}");
    wait_until_done(&registry, id).await;
}
