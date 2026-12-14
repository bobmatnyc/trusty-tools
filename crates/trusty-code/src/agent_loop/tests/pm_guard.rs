//! Agent-loop wiring guards for tm's pm-guard on a tm-managed session (#12707).
//!
//! Why: "a command tm refuses never runs under tcode" is a claim about the
//! loop. These tests put a stub `tm` on the guard's `PATH`, script a `bash`
//! call, and count whether the tool ran.
//! What: a deny in tm's own output format refuses the call with tm's reason;
//! an allow dispatches after the guard saw a Claude Code `Bash` payload; a
//! missing `tm`, garbage output, an unexpected exit and a hung guard all
//! refuse (fail-closed); an unmanaged loop dispatches with no guard.
//! Test: this module.

use std::path::Path;
use std::time::Duration;

use super::*;
use crate::permissions::pm_guard::{FAIL_CLOSED_PREFIX, PmGuard};

/// The command the owner's done-when names.
const PUSH: &str = "git push origin HEAD:main";
/// A tm-managed session id, as `TM_MANAGED_SESSION_ID` carries it.
const SESSION: &str = "0b8f6a52-1c3d-4e5f-8a9b-0c1d2e3f4a5b";
/// The gate agent id of the run's top-level agent.
const TOP_LEVEL: &str = "pm-0b8f6a52";
/// tm's refusal text, in `build_pm_guard_deny_response`'s shape.
const TM_REASON: &str =
    "tm pm-guard: pushing to main is refused [policy GP-999 test-push; source: #12707]";

/// A `bash` tool that counts its executions and records each command
/// instead of running anything.
struct CountingBash {
    calls: Arc<AtomicUsize>,
    commands: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl ToolExecutor for CountingBash {
    fn name(&self) -> &str {
        "bash"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "bash",
                "description": "Run a shell command.",
                "parameters": {
                    "type": "object",
                    "properties": { "command": { "type": "string" } },
                    "required": ["command"]
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let command = args["command"].as_str().unwrap_or_default().to_string();
        self.commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(command);
        ToolResult::ok("bash: ran")
    }
}

/// Write an executable `tm` stub with `body` into `dir` (#6231-safe writer).
fn stub_tm(dir: &Path, body: &str) {
    trusty_common::exec_stub::write_executable(&dir.join("tm"), format!("#!/bin/sh\n{body}\n"))
        .unwrap_or_else(|e| panic!("stub tm in {dir:?}: {e}"));
}

/// A stub that records its stdin, argv and managed id, then prints `stdout`.
/// `PATH` is the stub's directory alone, so it uses absolute paths.
fn recording_stub(dir: &Path, stdout: &str) {
    let d = dir.display();
    stub_tm(
        dir,
        &format!(
            "/bin/cat > '{d}/payload.json'\n\
             printf '%s ' \"$@\" > '{d}/argv'\n\
             printf '%s' \"$TM_MANAGED_SESSION_ID\" > '{d}/session'\n\
             printf '%s' '{stdout}'"
        ),
    );
}

/// A managed guard whose `tm` is looked up in `dir` only.
fn guard_in(dir: &Path) -> PmGuard {
    PmGuard::new(SESSION, TOP_LEVEL).with_search_path(dir.as_os_str())
}

/// A loop over [bash PUSH, stop] with a counting `bash`, gated by a headless
/// gate for the top-level agent, carrying `guard` when given.
fn guarded_loop(guard: Option<PmGuard>) -> (AgentLoop, Arc<ScriptedLlm>, Arc<AtomicUsize>) {
    let (agent, llm, calls, _) = recorded_loop(guard);
    (agent, llm, calls)
}

/// The commands the counting `bash` ran.
type Ran = Arc<std::sync::Mutex<Vec<String>>>;

/// [`guarded_loop`], also returning the commands `bash` ran (#12707).
fn recorded_loop(guard: Option<PmGuard>) -> (AgentLoop, Arc<ScriptedLlm>, Arc<AtomicUsize>, Ran) {
    let calls = Arc::new(AtomicUsize::new(0));
    let commands: Ran = Arc::default();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(CountingBash {
        calls: Arc::clone(&calls),
        commands: Arc::clone(&commands),
    }));
    let llm = Arc::new(ScriptedLlm::from_json(&[
        bash_call_response("call-1", PUSH),
        stop_response("done"),
    ]));
    let mut ctx = crate::permissions::PermissionContext::headless(
        crate::permissions::PermissionMode::Default,
    );
    if let Some(guard) = guard {
        ctx = ctx.with_pm_guard(Arc::new(guard));
    }
    let gate = ctx.gate_for(
        Arc::new(crate::agents::config::AgentConfig::default()),
        TOP_LEVEL,
    );
    let agent = make_loop(llm.clone(), Arc::new(registry), AgentLoopConfig::default())
        .with_permission_gate(Arc::new(gate));
    (agent, llm, calls, commands)
}

/// Run `agent` and return the tool-result text fed back to the model.
async fn run_and_read_result(agent: AgentLoop, llm: &ScriptedLlm) -> String {
    agent
        .run("system", "task")
        .await
        .expect("a refused call must not abort the loop");
    llm.requests()
        .into_iter()
        .flatten()
        .filter_map(|m| m.content.clone())
        .find(|c| c.contains("tm pm-guard") || c.contains("bash: ran"))
        .unwrap_or_default()
}

/// (#12707) tm's deny refuses the call: the tool never runs, the model gets
/// tm's reason, and tm saw the Claude Code `Bash` payload it judges.
/// Test: this test.
#[tokio::test]
async fn managed_bash_deny_never_dispatches() {
    let dir = tempfile::tempdir().expect("tempdir");
    let deny = format!(
        r#"{{"hookSpecificOutput":{{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"{TM_REASON}"}}}}"#
    );
    recording_stub(dir.path(), &deny);
    let (agent, llm, calls) = guarded_loop(Some(guard_in(dir.path())));

    let result = run_and_read_result(agent, &llm).await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a refused call must not run"
    );
    assert!(
        result.contains(TM_REASON),
        "the model must get tm's reason: {result:?}"
    );
    let payload: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("payload.json")).expect("tm read a payload"),
    )
    .expect("the payload is JSON");
    assert_eq!(payload["tool_name"], "Bash");
    assert_eq!(payload["tool_input"]["command"], PUSH);
    assert_eq!(payload["hook_event_name"], "PreToolUse");
    assert_eq!(payload["session_id"], SESSION);
    assert!(payload.get("agent_id").is_none(), "{payload}");
    let argv = std::fs::read_to_string(dir.path().join("argv")).expect("argv");
    assert_eq!(argv.trim(), "hook --pm-guard");
    let session = std::fs::read_to_string(dir.path().join("session")).expect("session");
    assert_eq!(session, SESSION);
}

/// An allow (exit 0, no output) dispatches the call once, after tm judged it.
/// Test: this test.
#[tokio::test]
async fn managed_bash_allow_dispatches_after_the_guard_answers() {
    let dir = tempfile::tempdir().expect("tempdir");
    recording_stub(dir.path(), "");
    let (agent, llm, calls) = guarded_loop(Some(guard_in(dir.path())));

    let result = run_and_read_result(agent, &llm).await;

    assert_eq!(calls.load(Ordering::SeqCst), 1, "{result:?}");
    assert!(
        dir.path().join("payload.json").exists(),
        "the guard must have been asked before the call ran"
    );
}

/// Run a managed loop whose guard is `guard` and assert a fail-closed refusal.
async fn assert_fail_closed(guard: PmGuard, needle: &str) {
    let (agent, llm, calls) = guarded_loop(Some(guard));
    agent
        .run("system", "task")
        .await
        .expect("a refused call must not abort the loop");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "fail-closed: the tool must not run"
    );
    let refusal = llm
        .requests()
        .into_iter()
        .flatten()
        .filter_map(|m| m.content.clone())
        .find(|c| c.contains(FAIL_CLOSED_PREFIX))
        .expect("the model must get the fail-closed refusal");
    assert!(refusal.contains(needle), "{refusal}");
}

/// (#12707, fail-closed) No `tm` on `PATH` refuses the call.
/// Test: this test.
#[tokio::test]
async fn a_missing_tm_refuses_the_call() {
    let empty = tempfile::tempdir().expect("tempdir");
    assert_fail_closed(guard_in(empty.path()), "could not be started").await;
}

/// (#12707, fail-closed) Output that is no hook decision refuses the call.
/// Test: this test.
#[tokio::test]
async fn garbage_guard_output_refuses_the_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub_tm(dir.path(), "/bin/cat > /dev/null\necho 'not json at all'");
    assert_fail_closed(guard_in(dir.path()), "cannot parse").await;
}

/// (#12707, fail-closed) An exit code with no blocking meaning refuses.
/// Test: this test.
#[tokio::test]
async fn an_unexpected_exit_code_refuses_the_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub_tm(dir.path(), "/bin/cat > /dev/null\nexit 1");
    assert_fail_closed(guard_in(dir.path()), "exit code 1").await;
}

/// (#12707, fail-closed) A guard that never answers is refused at the timeout.
/// Test: this test.
#[tokio::test]
async fn a_guard_that_never_answers_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    stub_tm(dir.path(), "/bin/cat > /dev/null\nexec /bin/sleep 30");
    let guard = guard_in(dir.path()).with_timeout(Duration::from_millis(500));
    let started = std::time::Instant::now();
    assert_fail_closed(guard, "did not answer").await;
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the timeout must bound the wait"
    );
}

/// NEGATIVE CONTROL (#12707): an unmanaged loop has no guard and dispatches.
/// Test: this test.
#[tokio::test]
async fn unmanaged_loop_dispatches_without_a_guard() {
    let (agent, llm, calls) = guarded_loop(None);
    let result = run_and_read_result(agent, &llm).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "{result:?}");
}

/// tm's lease rule (#8261) in `rewrite_response`'s shape: no decision, the
/// command wrapped in `tm build-lease`.
const LEASED: &str = "tm build-lease -- git push origin HEAD:main";

/// Run a managed loop whose stub `tm` prints `stdout`; return what ran and
/// the tool result the model got.
async fn run_with_tm_output(stdout: &str) -> (Vec<String>, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    recording_stub(dir.path(), stdout);
    let (agent, llm, _, commands) = recorded_loop(Some(guard_in(dir.path())));
    agent
        .run("system", "task")
        .await
        .expect("a refused call must not abort the loop");
    let result = llm
        .requests()
        .into_iter()
        .flatten()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .next()
        .unwrap_or_default();
    let ran = commands.lock().unwrap_or_else(|p| p.into_inner()).clone();
    (ran, result)
}

/// (#12707, H3) A lease rewrite runs the rewritten command, as Claude Code
/// does, never the original.
/// Test: this test.
#[tokio::test]
async fn a_lease_rewrite_runs_the_rewritten_command() {
    let rewrite = format!(
        r#"{{"hookSpecificOutput":{{"hookEventName":"PreToolUse","updatedInput":{{"command":"{LEASED}"}}}}}}"#
    );
    let (ran, result) = run_with_tm_output(&rewrite).await;
    assert_eq!(ran, vec![LEASED.to_string()], "{result:?}");
}

/// (#12707, H3) A deny alongside a rewrite still denies.
/// Test: this test.
#[tokio::test]
async fn a_tm_rewrite_with_deny_still_denies() {
    let deny = format!(
        r#"{{"hookSpecificOutput":{{"permissionDecision":"deny","permissionDecisionReason":"{TM_REASON}","updatedInput":{{"command":"{LEASED}"}}}}}}"#
    );
    let (ran, result) = run_with_tm_output(&deny).await;
    assert!(ran.is_empty(), "{ran:?}");
    assert!(result.contains(TM_REASON), "{result:?}");
}

/// (#12707, H3) A rewrite tcode cannot apply faithfully refuses the call
/// with a reason that names the guard.
/// Test: this test.
#[tokio::test]
async fn an_unappliable_rewrite_is_refused() {
    let rewrite = format!(
        r#"{{"hookSpecificOutput":{{"updatedInput":{{"command":"{LEASED}","run_in_background":true}}}}}}"#
    );
    let (ran, result) = run_with_tm_output(&rewrite).await;
    assert!(ran.is_empty(), "{ran:?}");
    assert!(result.contains(FAIL_CLOSED_PREFIX), "{result:?}");
    assert!(result.contains("tm hook --pm-guard"), "{result:?}");
}

/// (#12707, M1) A tm `ask` in a run no client can answer is refused, never
/// treated as an allow.
/// Test: this test.
#[tokio::test]
async fn a_headless_ask_is_refused() {
    let ask = r#"{"hookSpecificOutput":{"permissionDecision":"ask","permissionDecisionReason":"confirm the push"}}"#;
    let (ran, result) = run_with_tm_output(ask).await;
    assert!(ran.is_empty(), "{ran:?}");
    assert!(
        result.contains(crate::permissions::gate::PM_GUARD_HEADLESS_ASK),
        "{result:?}"
    );
    assert!(result.contains("confirm the push"), "{result:?}");
}
