//! #12518 S2b: goals, todos, approvals and budget survive a restart; the
//! strict `session_id` arm of `session.*` restores; the drain's backoff and
//! shutdown report.
//!
//! Why: S2a rebuilt the session record and its text turns only. S2b adds the
//! working state a pane shows (design `docs/design/tc-durable-session-design.md`,
//! section 6, S2b row and restart test) and the plain-`session_id` lookup ta,
//! the GUI and the TUI send.
//! What: drives `SessionRegistry` + `DurableStore` against the stateful fake
//! (`session::durable_fake`); a dropped registry is the simulated restart.
//! Test: this file IS the test.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::durable::{DurableStore, RETRY_BASE, SlotAspect, next_drain_delay};
use super::durable_fake::{FakeDrawer, FakeMemory, FakeState, spawn_fake_memory};
use super::registry::SessionRegistry;
use crate::agents::config::{AgentConfig, AgentInfo};
use crate::binding::ProjectBinding;
use crate::events::{Event, TodoItem, TodoStatus};
use crate::jsonrpc::{ConnectionContext, Router};
use crate::permissions::gate::REMEMBERED_SOURCE;
use crate::permissions::{
    DenySource, Outcome, PermissionBroker, PermissionContext, PermissionDecision, PermissionEvents,
    PermissionGate, PermissionMode,
};

const ID: &str = "2e3d4c5b-6a7f-4b8c-9d0e-1f2a3b4c5d6e";
const UNKNOWN: &str = "9f8e7d6c-5b4a-4c3d-8e2f-1a0b9c8d7e6f";

fn fake() -> FakeState {
    Arc::new(std::sync::Mutex::new(FakeMemory::default()))
}

fn binding(project: &std::path::Path) -> ProjectBinding {
    ProjectBinding::resolve(Some(project.to_path_buf())).expect("project binds")
}

/// A daemon-shaped registry: durable store on `socket`, restoring a plain
/// `session_id` from `project`'s palace.
fn durable_registry(socket: &std::path::Path, project: &std::path::Path) -> Arc<SessionRegistry> {
    let store = DurableStore::new(socket.to_path_buf()).with_boot_binding(binding(project));
    Arc::new(SessionRegistry::new().with_durable_store(Arc::new(store)))
}

async fn call(
    registry: &Arc<SessionRegistry>,
    method: &str,
    params: Value,
) -> trusty_mcp::Response {
    let mut router = Router::new();
    super::protocol::register(
        &mut router,
        Arc::clone(registry),
        crate::workstreams::test_shared_store().await,
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    let req = trusty_mcp::Request {
        jsonrpc: Some("2.0".to_string()),
        id: Some(json!(1)),
        method: method.to_string(),
        params: Some(params),
    };
    router.dispatch(req, &ConnectionContext::new(tx)).await
}

fn create_params(project: &std::path::Path) -> Value {
    json!({
        "task": "ship it",
        "managed_session_id": ID,
        "project": project.to_string_lossy(),
    })
}

fn slot_key(aspect: &str) -> String {
    format!("tc-session:{ID}/{aspect}")
}

/// Wait (bounded) until every named slot holds a drawer. Returns whether
/// they all arrived; the caller's assertions say what was missing.
async fn await_slots(state: &FakeState, aspects: &[&str], bound: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + bound;
    loop {
        let all = {
            let mem = state.lock().unwrap_or_else(|e| e.into_inner());
            aspects.iter().all(|a| mem.slot(&slot_key(a)).is_some())
        };
        if all || tokio::time::Instant::now() >= deadline {
            return all;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn measurement(pct: u8) -> crate::agent_loop::ContextBudgetSnapshot {
    crate::agent_loop::ContextBudgetSnapshot {
        context_window: 200_000,
        overhead_tokens: 12_000,
        overhead_cap_tokens: 40_000,
        working_context_pct: pct,
        overhead_pct: 6,
        within_budget: true,
        fired: false,
        rounds: 0,
    }
}

fn todos() -> Vec<TodoItem> {
    vec![TodoItem {
        content: "write the restart test".to_string(),
        status: TodoStatus::InProgress,
    }]
}

/// Mint `ID` on `registry`, give it a transcript (so a goal can be set), and
/// set a goal: the state every S2b test starts from.
async fn mint_with_goal(registry: &Arc<SessionRegistry>, project: &std::path::Path) {
    let resp = call(registry, "session.create", create_params(project)).await;
    assert!(resp.error.is_none(), "create: {:?}", resp.error);
    let transcript = registry
        .begin_pm_transcript(ID, "system", "first task")
        .expect("seed transcript");
    registry.store_pm_transcript(ID, transcript);
    registry.set_goal(ID, 1, "ship S2b").expect("set goal");
}

/// #12518 S2b, the design's restart test: goals, a todo list, a pending
/// approval and the context budget are set; the registry dies (no shutdown
/// flush, as on `kill -9`); a new registry adopts the managed id. The goals
/// and todo rows (`idle`, i.e. `running: false`) come back, the pending
/// approval reads `expired`, the budget is restored, and a grant remembered
/// through the daemon's permission wiring is gone: the same `bash` call on the
/// restored session raises a fresh `PermissionRequested`, although the decoded
/// `/approvals` slot records the grant. Fails before S2b: `get_goals` returns `[]`.
/// Test: this test.
#[tokio::test]
async fn goals_todos_approvals_and_budget_survive_a_restart() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");

    let before = durable_registry(memory.socket(), project.path());
    mint_with_goal(&before, project.path()).await;
    before
        .set_agent_todos(ID, "python-engineer", "eng-1", todos())
        .expect("todos");
    before
        .record_permission_requested(ID, "req-1", "pm", "pm-1", "bash", "ls -la", "ask")
        .expect("approval");
    before
        .record_context_budget(ID, &measurement(42))
        .expect("budget");
    // #12518 (S2b): remember a grant through the daemon's wiring (this
    // session's broker slot, the registry as event sink), so the restart
    // below must drop a grant that really was held.
    let watch = before.claim_prompter(ID).expect("watch the session");
    let broker = Arc::new(PermissionBroker::new());
    let gate = daemon_gate(&broker, &before);
    let answering = answer_next_bash_request(
        &broker,
        &before,
        PermissionDecision::AllowForSession { pattern: None },
    );
    assert_eq!(gate.resolve("bash", &ls_la()).await, Outcome::Allow);
    answering.await.expect("answering task");
    assert_eq!(gate.resolve("bash", &ls_la()).await, Outcome::Allow);
    assert_eq!(
        remembered_allows(&before),
        1,
        "the grant was held and reused before the restart"
    );
    // The coalescing drain writes the staged slots; then the process dies.
    await_slots(
        &state,
        &["goals", "todos", "approvals", "budget"],
        Duration::from_secs(5),
    )
    .await;
    // The `/approvals` slot the restart decodes records the grant decision.
    assert!(
        await_slot_text(&state, "approvals", "allow_for_session").await,
        "the approvals slot holds the grant decision"
    );
    drop(gate);
    drop(watch);
    drop(before);
    drop(broker);

    let after = durable_registry(memory.socket(), project.path());
    let resp = call(&after, "session.create", create_params(project.path())).await;
    assert!(resp.error.is_none(), "adopt: {:?}", resp.error);

    let goals = after.get_goals(ID).expect("goals");
    assert_eq!(goals.len(), 1, "goals lost across the restart: {goals:?}");
    assert_eq!((goals[0].slot, goals[0].text.as_str()), (1, "ship S2b"));
    assert_eq!(goals[0].source, crate::agent_loop::GoalSource::Operator);

    let agents = after.get_agents(ID).expect("agents");
    let row = agents
        .iter()
        .find(|a| a.agent_id == "eng-1")
        .unwrap_or_else(|| panic!("todo row lost across the restart: {agents:?}"));
    assert_eq!(row.name, "python-engineer");
    assert_eq!(row.state, "idle", "a restored row is not running");
    assert_eq!(row.todos, todos());

    let expired = after.replay(ID).expect("replay").into_iter().any(|e| {
        matches!(&e.event, Event::PermissionResolved { request_id, decision, .. }
            if request_id == "req-1" && decision == "expired")
    });
    assert!(expired, "the pending approval must read expired");

    let budget = json!(after.get_context_budget(ID).expect("budget"));
    assert_eq!(budget["status"], "recorded", "budget lost: {budget}");
    assert_eq!(budget["working_context_pct"], 42, "{budget}");
    assert_eq!(budget["context_window_tokens"], 200_000, "{budget}");
    assert_eq!(budget["working_context_pct_low_water_mark"], 42, "{budget}");
    assert_eq!(budget["working_context_pct_sample_count"], 1, "{budget}");

    // #12518 (S2b): a restarted daemon mints one broker for its life
    // (`serve::build_router_at`). The same tool call on the restored session
    // asks again: a fresh `PermissionRequested`, no `remembered` auto-allow,
    // although the decoded `/approvals` slot holds the earlier grant.
    let _watch = after
        .claim_prompter(ID)
        .expect("watch the restored session");
    let broker = Arc::new(PermissionBroker::new());
    let gate = daemon_gate(&broker, &after);
    let answering = answer_next_bash_request(&broker, &after, PermissionDecision::Deny);
    let outcome = gate.resolve("bash", &ls_la()).await;
    answering.await.expect("answering task");
    assert_eq!(remembered_allows(&after), 0, "no grant may be reused");
    assert_eq!(
        bash_requests(&after).len(),
        1,
        "the tool call must ask again after a restart"
    );
    assert!(
        matches!(
            outcome,
            Outcome::Denied {
                source: DenySource::Client,
                ..
            }
        ),
        "the client's answer decides, not a restored grant: {outcome:?}"
    );
}

/// `ls -la` as `bash` arguments.
fn ls_la() -> Value {
    json!({"command": "ls -la"})
}

/// An agent whose `bash` calls hit an `ask` rule.
fn ask_bash_agent() -> Arc<AgentConfig> {
    let doc = "---\nname: t\nrole: engineer\npermissions:\n  bash: ask\n---\n\nBody.\n";
    let permissions = crate::permissions::parse_permissions("t", doc).expect("permissions block");
    Arc::new(AgentConfig {
        agent: AgentInfo {
            name: "t".into(),
            ..Default::default()
        },
        permissions,
        ..Default::default()
    })
}

/// One agent's gate wired as `task::executor` wires a daemon run: this
/// session's slot in `broker`, with `registry` as the event sink.
fn daemon_gate(broker: &PermissionBroker, registry: &Arc<SessionRegistry>) -> PermissionGate {
    PermissionContext {
        mode: PermissionMode::Default,
        timeout: Duration::from_secs(5),
        session_id: ID.to_string(),
        ask: Some(broker.session(ID)),
        events: Some(Arc::clone(registry) as Arc<dyn PermissionEvents>),
        root: None,
        delegator: None,
        pm_guard: None,
    }
    .gate_for(ask_bash_agent(), "pm-1")
}

/// Request ids of the `bash` `PermissionRequested` events the gate made on
/// `ID` (the directly recorded `req-1` excluded).
fn bash_requests(registry: &SessionRegistry) -> Vec<String> {
    registry
        .replay(ID)
        .expect("replay")
        .into_iter()
        .filter_map(|e| match e.event {
            Event::PermissionRequested {
                request_id, tool, ..
            } if tool == "bash" && request_id != "req-1" => Some(request_id),
            _ => None,
        })
        .collect()
}

/// How many calls on `ID` a remembered grant allowed without asking.
fn remembered_allows(registry: &SessionRegistry) -> usize {
    registry
        .replay(ID)
        .expect("replay")
        .into_iter()
        .filter(|e| {
            matches!(&e.event, Event::PermissionResolved { source, .. }
                if source == REMEMBERED_SOURCE)
        })
        .count()
}

/// Answer the next new `bash` request on `ID` through `broker`, as
/// `session.permission.respond` does (5 s bound).
fn answer_next_bash_request(
    broker: &Arc<PermissionBroker>,
    registry: &Arc<SessionRegistry>,
    decision: PermissionDecision,
) -> tokio::task::JoinHandle<()> {
    let seen = bash_requests(registry).len();
    let (broker, registry) = (Arc::clone(broker), Arc::clone(registry));
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let request_id = loop {
            if let Some(id) = bash_requests(&registry).get(seen) {
                break id.clone();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no permission request"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        broker.respond(ID, &request_id, decision).expect("respond");
    })
}

/// Wait (bounded) until the `aspect` slot's live drawer contains `needle`.
async fn await_slot_text(state: &FakeState, aspect: &str, needle: &str) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let found = {
            let mem = state.lock().unwrap_or_else(|e| e.into_inner());
            mem.slot(&slot_key(aspect))
                .is_some_and(|d| d.content.contains(needle))
        };
        if found || tokio::time::Instant::now() >= deadline {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// #12518 S2b: `session.get_goals` with a plain `session_id` (what ta, the GUI
/// and the TUI send) restores a durable session after a restart. Fails before
/// S2b: `session_not_found`.
/// Test: this test.
#[tokio::test]
async fn strict_session_id_restores_a_durable_session_on_get_goals() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let before = durable_registry(memory.socket(), project.path());
    mint_with_goal(&before, project.path()).await;
    await_slots(&state, &["goals"], Duration::from_secs(5)).await;
    drop(before);

    let after = durable_registry(memory.socket(), project.path());
    let resp = call(&after, "session.get_goals", json!({"session_id": ID})).await;
    assert!(resp.error.is_none(), "get_goals: {:?}", resp.error);
    let goals = resp.result.expect("result")["goals"].clone();
    assert_eq!(goals[0]["text"], "ship S2b", "{goals}");
    assert_eq!(after.list().len(), 1, "restored once, under the same id");

    // An id memory has no record of is still `session_not_found`.
    let resp = call(&after, "session.status", json!({"session_id": UNKNOWN})).await;
    let err = resp.error.expect("unknown id");
    assert_eq!(err.code, -32007, "{err:?}");
    assert_eq!(after.list().len(), 1, "nothing minted for an unknown id");
}

/// #12518 S2b: with memory unreachable, a plain `session_id` the registry does
/// not hold is the retryable `-32011` and nothing is registered. Fails before
/// S2b: `-32007 session_not_found`.
/// Test: this test.
#[tokio::test]
async fn strict_session_id_fails_closed_when_memory_is_down() {
    let project = tempfile::tempdir().expect("project");
    let dead = tempfile::tempdir().expect("dead socket dir");
    let after = durable_registry(&dead.path().join("memory.sock"), project.path());
    for method in ["session.get_goals", "session.get_agents", "session.status"] {
        let resp = call(&after, method, json!({"session_id": ID})).await;
        let err = resp.error.expect("memory down must fail closed");
        assert_eq!(err.code, -32011, "{method}: {err:?}");
        let data = err.data.clone().unwrap_or_default();
        assert_eq!(data["retryable"], true, "{method}: {err:?}");
    }
    assert!(after.list().is_empty(), "no session may be registered");
}

/// #12518 S2b (drain LOW 1): the retry delay grows only after a pass that had
/// a failure. A value staged during a successful pass goes back to the
/// coalesce path, so a busy healthy session keeps the normal write interval.
/// Fails before S2b: any pending slot after a pass grows the delay.
/// Test: this test.
#[test]
fn the_retry_delay_grows_only_after_a_failed_pass() {
    let one = Some(RETRY_BASE);
    assert_eq!(next_drain_delay(None, false, true), None, "healthy, busy");
    assert_eq!(next_drain_delay(one, false, true), None, "recovered, busy");
    assert_eq!(next_drain_delay(None, true, true), one, "first failure");
    assert_eq!(
        next_drain_delay(one, true, true),
        Some(RETRY_BASE * 2),
        "second failure doubles"
    );
    assert_eq!(next_drain_delay(one, true, false), None, "nothing pending");
}

/// #12518 S2b (drain LOW 2): a slot requeued after `shutdown_flush` took its
/// snapshot is reported: the pass returns `false`. Here the drain-side write
/// of session A is in flight and fails while shutdown flushes session B.
/// Fails before S2b: `shutdown_flush` returns `true` with A unwritten.
/// Test: this test.
#[tokio::test]
async fn shutdown_flush_reports_slots_still_pending_after_its_pass() {
    const OTHER: &str = "3f4e5d6c-7b8a-4c9d-8e0f-2a3b4c5d6e7f";
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let store = Arc::new(DurableStore::new(memory.socket().to_path_buf()));
    store.track_for_test(ID);
    store.track_for_test(OTHER);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    {
        let mut mem = state.lock().unwrap_or_else(|e| e.into_inner());
        mem.fail_slot_writes = 1;
        mem.write_gate = Some(Arc::clone(&gate));
    }
    store.stage(ID, SlotAspect::Record, &json!({"v": "a"}));
    let in_flight = {
        let store = Arc::clone(&store);
        tokio::spawn(async move { store.flush(ID).await })
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .calls
        .iter()
        .any(|c| c == "slot_write_failed")
    {
        assert!(tokio::time::Instant::now() < deadline, "write never sent");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    store.stage(OTHER, SlotAspect::Record, &json!({"v": "b"}));
    let shutdown = {
        let store = Arc::clone(&store);
        tokio::spawn(async move { store.shutdown_flush(Duration::from_secs(5)).await })
    };
    // Let shutdown snapshot B and queue behind A's in-flight write.
    tokio::time::sleep(Duration::from_millis(100)).await;
    gate.add_permits(10);

    assert!(in_flight.await.expect("join").is_err(), "A's write fails");
    let finished = shutdown.await.expect("join");
    assert_eq!(store.pending_slots(OTHER), 0, "B was written");
    assert_eq!(store.pending_slots(ID), 1, "A was requeued");
    assert!(!finished, "slots still pending must be reported");
}

/// #12518 S2b: the first run after a restore starts with the restored goals in
/// its transcript, keeping their source and timestamp, and `get_goals` keeps
/// reporting them once that transcript is stored back.
/// Test: this test.
#[tokio::test]
async fn restored_goals_seed_the_next_runs_transcript() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let before = durable_registry(memory.socket(), project.path());
    mint_with_goal(&before, project.path()).await;
    let original = before.get_goals(ID).expect("goals");
    await_slots(&state, &["goals"], Duration::from_secs(5)).await;
    drop(before);

    let after = durable_registry(memory.socket(), project.path());
    let resp = call(&after, "session.create", create_params(project.path())).await;
    assert!(resp.error.is_none(), "adopt: {:?}", resp.error);
    let transcript = after
        .begin_pm_transcript(ID, "system", "next task")
        .expect("seed");
    let seeded = transcript.goals_handle().lock().expect("goals").occupied();
    assert_eq!(seeded.len(), 1, "{seeded:?}");
    assert_eq!(seeded[0].0, 1);
    assert_eq!(seeded[0].1.text, "ship S2b");
    assert_eq!(seeded[0].1.updated_at, original[0].updated_at);
    after.store_pm_transcript(ID, transcript);
    let goals = after.get_goals(ID).expect("goals");
    assert_eq!(goals.len(), 1, "{goals:?}");
}

/// The restore listing's drawer limit (`durable_restore::RESTORE_LIST_LIMIT`).
const RESTORE_LIST_LIMIT: usize = 2000;

/// #12518 S2b (critic HIGH): a live `/goals` slot that an incomplete restore
/// listing does not return is unknown, not empty. Displaced `/budget` rows
/// fill the session listing past its limit, so `/goals` is the oldest live
/// row and falls off it. After the restore and one run, the `/goals` slot
/// still holds the original goal; a slot whose own read is also incomplete
/// fails the adopt closed. Fails before the fix: the restore decodes
/// `goals: []` and the run's end writes `[]` over the real slot.
/// Test: this test.
#[tokio::test]
async fn a_goals_slot_past_an_incomplete_listing_is_never_overwritten() {
    let state = fake();
    let memory = spawn_fake_memory(Arc::clone(&state)).await;
    let project = tempfile::tempdir().expect("project");
    let before = durable_registry(memory.socket(), project.path());
    mint_with_goal(&before, project.path()).await;
    before
        .record_context_budget(ID, &measurement(42))
        .expect("budget");
    await_slots(&state, &["record", "budget"], Duration::from_secs(5)).await;
    assert!(
        await_slot_text(&state, "goals", "ship S2b").await,
        "the goal reached its slot"
    );
    drop(before);

    // Many budget writes later: displaced `/budget` rows, then the live
    // budget and record rewritten newest, as each PM turn and run end does.
    {
        let mut mem = state.lock().unwrap_or_else(|e| e.into_inner());
        let mut live = Vec::new();
        for aspect in ["budget", "record"] {
            let key = slot_key(aspect);
            let at = mem
                .drawers
                .iter()
                .position(|d| d.fact_key.as_deref() == Some(key.as_str()))
                .expect("live slot");
            live.push(mem.drawers.remove(at));
        }
        let displaced = FakeDrawer {
            content: json!({"working_context_pct": 41}).to_string(),
            tags: vec![
                format!("tcsess:{ID}"),
                "tcstate:budget".to_string(),
                format!("tcslot:{ID}/budget"),
            ],
            fact_key: None,
            expires_at: None,
        };
        for _ in 0..RESTORE_LIST_LIMIT {
            mem.drawers.push(displaced.clone());
        }
        mem.drawers.extend(live);
    }
    let goals_writes = |state: &FakeState| {
        let mem = state.lock().unwrap_or_else(|e| e.into_inner());
        mem.drawers
            .iter()
            .filter(|d| d.tags.iter().any(|t| t == "tcstate:goals"))
            .count()
    };
    let writes_before_run = goals_writes(&state);

    let after = durable_registry(memory.socket(), project.path());
    let resp = call(&after, "session.create", create_params(project.path())).await;
    assert!(resp.error.is_none(), "adopt: {:?}", resp.error);
    // One run: its transcript is seeded, then stored back at its end.
    let transcript = after
        .begin_pm_transcript(ID, "system", "next task")
        .expect("seed");
    after.store_pm_transcript(ID, transcript);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while goals_writes(&state) == writes_before_run && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let goals = {
        let mem = state.lock().unwrap_or_else(|e| e.into_inner());
        mem.slot(&slot_key("goals"))
            .expect("goals slot")
            .content
            .clone()
    };
    assert!(
        goals.contains("ship S2b"),
        "the run overwrote the real goals: {goals}"
    );
    let restored = after.get_goals(ID).expect("goals");
    assert_eq!(restored.len(), 1, "goals restored: {restored:?}");

    // A slot whose own read is incomplete too stays unknown: the adopt fails
    // closed (`-32011`) and registers nothing.
    state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .force_truncated = true;
    let third = durable_registry(memory.socket(), project.path());
    let resp = call(&third, "session.create", create_params(project.path())).await;
    let err = resp.error.expect("an unknown slot must fail closed");
    assert_eq!(err.code, -32011, "{err:?}");
    assert!(third.list().is_empty(), "no session may be registered");
}
