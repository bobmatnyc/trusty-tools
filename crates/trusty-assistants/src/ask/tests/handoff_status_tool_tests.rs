//! `handoff_status`: an owner turn reads a keyed handoff's state without
//! dispatching (#12797).
//!
//! Why: a long task continues as a keyed handoff; a later turn must report
//! its state from the ledgers and the target, never propose or dispatch it
//! again, and never show a session id, socket path or token.
//! What: the tool over a fake target reader, its reply shape, the engine with
//! the scripted model asking twice, and the tool list per scope.
//! Test: this module IS the test surface.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::{Scripted, empty_servers, instance, text, tool_call, tool_names, unbound};
use crate::ask::about_me::{AboutTurn, is_acting_class, is_read_class};
use crate::ask::tool_fence::fenced_body;
use crate::ask::tools::build_registry_bound;
use crate::ask::tools::handoff_status_tool::{
    HANDOFF_STATUS_TOOL_NAME, HandoffStatusTool, NO_SUCH_KEY, NOT_FINISHED, plain_word, reply,
};
use crate::ask::{AskEngine, AskOrigin, Origin, turn_prompt};
use crate::assistants::AssistantHome;
use crate::handoff::approvals::{Approvals, propose};
use crate::handoff::status::{
    LedgerState, LiveState, NO_LINKED_SESSION, StatusQuery, StatusReport, TargetReader,
    decode_tc_status, render_result, status,
};
use crate::handoff::tests::{FakeArchitect, FakeTc, FakeTm};
use crate::handoff::{Clients, HandoffArgs, Ledger, Target, handoff};

/// The key the owner asks about in the engine test.
const KEY: &str = "as-t2k-code-1";

/// A target that answers from a map and records every read.
#[derive(Default)]
struct FakeReader {
    answers: Mutex<HashMap<String, LiveState>>,
    reads: Mutex<Vec<(Target, String)>>,
}

impl FakeReader {
    fn answer(&self, handle: &str, live: LiveState) {
        self.answers
            .lock()
            .expect("answers")
            .insert(handle.to_string(), live);
    }

    fn reads(&self) -> Vec<(Target, String)> {
        self.reads.lock().expect("reads").clone()
    }
}

#[async_trait]
impl TargetReader for FakeReader {
    async fn read(&self, target: Target, handle: &str) -> Result<LiveState, String> {
        self.reads
            .lock()
            .expect("reads")
            .push((target, handle.to_string()));
        self.answers
            .lock()
            .expect("answers")
            .get(handle)
            .cloned()
            .ok_or_else(|| format!("no answer for {handle} at /tmp/tcode.sock"))
    }
}

fn live(state: &str, finished: Option<bool>, output: Option<&str>) -> LiveState {
    LiveState {
        state: state.into(),
        finished,
        output: output.map(str::to_string),
    }
}

/// Every file under `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).expect("read file"));
            }
        }
    }
    out
}

/// Give `home` a `config.toml` whose `project_dir` is a fresh directory.
fn with_project(home: &AssistantHome) -> tempfile::TempDir {
    let project = tempfile::tempdir().expect("project");
    let config = format!(
        "id = \"assistant\"\nproject_dir = \"{}\"\n",
        project.path().display()
    );
    std::fs::write(home.config_path(), config).expect("config");
    project
}

/// Hand `build it` to the fake tc under `key`; returns the handle.
async fn dispatch_tc(home: &AssistantHome, tc: &FakeTc, key: &str) -> String {
    let (tm, architect) = (FakeTm::default(), FakeArchitect::default());
    let args = HandoffArgs {
        instance: "izzie".into(),
        target: Target::Tc,
        key: Some(key.into()),
        task: "build it".into(),
    };
    let clients = Clients {
        tm: &tm,
        tc,
        architect: &architect,
    };
    handoff(home, &args, clients).await.expect("handoff").handle
}

/// The JSON a successful call returned.
fn body(result: ToolResult) -> Value {
    match result {
        ToolResult::Success { text, .. } => {
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
        }
        other => panic!("{other:?}"),
    }
}

/// Why: AC1 — the tool reads a dispatched key's ledger record and the
/// target's live state; it calls no dispatch hook and changes no byte under
/// the instance home. Once the target reports it finished, the result is
/// the target's output.
/// Test: itself.
#[tokio::test]
async fn a_dispatched_key_reads_its_state_and_changes_no_byte() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let _project = with_project(&home);
    let tc = FakeTc::default();
    let handle = dispatch_tc(&home, &tc, "k1").await;
    let reader = Arc::new(FakeReader::default());
    reader.answer(&handle, live("running", Some(false), None));
    let tool = HandoffStatusTool::with_reader(home.clone(), reader.clone());
    let before = tree(home.path());

    let running = body(tool.execute(json!({ "key": "k1" })).await);
    assert_eq!(running["key"], "k1");
    assert_eq!(running["ledger"], "dispatched");
    assert_eq!(running["state"], "running");
    assert_eq!(running["result"], NOT_FINISHED);

    reader.answer(&handle, live("finished", Some(true), Some("built it")));
    let done = body(tool.execute(json!({ "key": "k1" })).await);
    assert_eq!(done["state"], "finished");
    assert_eq!(done["result"], "built it");

    assert_eq!(
        reader.reads(),
        vec![(Target::Tc, handle.clone()), (Target::Tc, handle.clone())]
    );
    assert_eq!(tc.seen().len(), 1, "no second dispatch");
    assert_eq!(tree(home.path()), before, "no byte changed");
    for reply in [&running, &done] {
        assert!(!reply.to_string().contains(&handle), "{reply}");
    }
}

/// Why: AC2 — an unknown key answers plainly, reads no target and creates
/// no ledger.
/// Test: itself.
#[tokio::test]
async fn an_unknown_key_answers_plainly_and_creates_no_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let reader = Arc::new(FakeReader::default());
    let tool = HandoffStatusTool::with_reader(home.clone(), reader.clone());
    let before = tree(home.path());

    let reply = body(tool.execute(json!({ "key": "nope" })).await);
    assert_eq!(reply["key"], "nope");
    assert_eq!(reply["result"], NO_SUCH_KEY);
    assert!(reader.reads().is_empty());
    assert_eq!(tree(home.path()), before, "no file created");
    match tool.execute(json!({})).await {
        ToolResult::Error { message, .. } => assert!(message.contains("key"), "{message}"),
        other => panic!("{other:?}"),
    }
}

/// A report for key `k` at tc with handle `tc-secret-9`.
fn report(
    ledger: LedgerState,
    state: Option<&str>,
    finished: Option<bool>,
    output: Option<&str>,
    unavailable: Option<&str>,
) -> StatusReport {
    StatusReport {
        key: Some("k".into()),
        target: Target::Tc,
        ledger: Some(ledger),
        handle: Some("tc-secret-9".into()),
        resolved_at: None,
        state: state.map(str::to_string),
        finished,
        state_unavailable: unavailable.map(str::to_string),
        note: None,
        output: output.map(str::to_string),
    }
}

/// Why: AC2 — the reply holds the key, the ledger word, one plain state
/// word and the result text; never the handle, a socket path or a failure
/// reason. A target state that is not a plain word shows as `unknown`.
/// Test: itself.
#[test]
fn the_reply_holds_only_plain_words_and_the_result() {
    use LedgerState::*;
    let cases = [
        (
            report(Proposed, None, None, None, None),
            "proposed",
            NOT_FINISHED,
        ),
        (
            report(Dispatched, Some("running"), Some(false), None, None),
            "running",
            NOT_FINISHED,
        ),
        (
            report(
                Dispatched,
                Some("finished"),
                Some(true),
                Some("done: 3 files"),
                None,
            ),
            "finished",
            "done: 3 files",
        ),
        (
            report(Dispatched, Some("/tmp/tcode.sock"), Some(false), None, None),
            "unknown",
            NOT_FINISHED,
        ),
        (
            report(
                Dispatched,
                None,
                None,
                None,
                Some("connect /tmp/tcode.sock: refused"),
            ),
            "unavailable",
            "not known; the target could not be read",
        ),
    ];
    for (report, state, result) in cases {
        let out = reply(&report);
        let mut keys: Vec<&str> = out
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["key", "ledger", "result", "state"], "{out}");
        assert_eq!(out["key"], "k");
        assert_eq!(out["state"], state, "{out}");
        assert_eq!(out["result"], result, "{out}");
        let shown = out.to_string();
        assert!(!shown.contains("tc-secret-9"), "{shown}");
        assert!(!shown.contains("tcode.sock"), "{shown}");
    }
    // #12797: a tm report, not a tc one; an unknown tc word is `unknown state`.
    let tm = reply(&StatusReport {
        target: Target::Tm,
        ..report(Dispatched, Some("active"), None, None, None)
    });
    assert_eq!(tm["state"], "active");
    assert_ne!(tm["result"], NOT_FINISHED, "tm reports no per-task end");
    assert_ne!(tm["result"], "unknown state", "{tm}");
    assert_eq!(plain_word("idle"), "idle");
    assert_eq!(plain_word("sess-ID-42"), "unknown");
    assert_eq!(plain_word(""), "unknown");
}

/// `reply` as the `ta handoff --result` text it must agree with: the
/// result alone once finished, else the result and a `state:` line.
fn as_result_text(reply: &Value) -> String {
    let (state, result) = (reply["state"].as_str(), reply["result"].as_str());
    match (state.unwrap_or_default(), result.unwrap_or_default()) {
        ("finished", result) => format!("{result}\n"),
        (state, result) => format!("{result}\nstate: {state}\n"),
    }
}

/// Why: #12797 — a tc run that ended `failed`, `cancelled`,
/// `deadline_exceeded` or `turn_cap_exceeded` holds no result, and a status
/// word tcode does not define is an unknown state. The tool reports that
/// state, never `finished`, `not finished` or tm's no-per-task-result
/// wording, and agrees with `ta handoff --result` for every state.
/// Test: itself.
#[tokio::test]
async fn an_ended_or_unknown_tc_run_reads_as_that_state_not_finished() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let _project = with_project(&home);
    let tc = FakeTc::default();
    let handle = dispatch_tc(&home, &tc, "k1").await;
    let reader = Arc::new(FakeReader::default());
    let tool = HandoffStatusTool::with_reader(home.clone(), reader.clone());
    let cases = [
        ("failed", "no result"),
        ("cancelled", "no result"),
        ("deadline_exceeded", "no result"),
        ("turn_cap_exceeded", "no result"),
        ("paused", "unknown state"),
    ];
    for (word, headline) in cases {
        let answer = json!({ "status": word, "result": { "summary": "half done" } });
        reader.answer(&handle, decode_tc_status(&answer).expect("decode"));
        let out = body(tool.execute(json!({ "key": "k1" })).await);
        assert_eq!(out["ledger"], "dispatched", "{word}: {out}");
        assert_eq!(out["state"], word, "{word}: {out}");
        assert_eq!(out["result"], headline, "{word}: {out}");
        let shown = out["result"].as_str().unwrap_or_default();
        assert!(!shown.contains("finished"), "{word}: {out}");
        assert!(!shown.contains("half done"), "{word}: {out}");
        assert!(!shown.contains("per-task"), "{word}: {out}");
    }

    // Every state, ended or not, reads the same through the tool and `--result`.
    let query = StatusQuery::Key("k1".into());
    for answer in [
        json!({ "status": "running" }),
        json!({ "status": "finished", "result": { "summary": "built it" } }),
        json!({ "status": "failed", "result": { "summary": "boom" } }),
        json!({ "status": "cancelled" }),
        json!({ "status": "deadline_exceeded" }),
        json!({ "status": "turn_cap_exceeded" }),
        json!({ "status": "paused" }),
    ] {
        reader.answer(&handle, decode_tc_status(&answer).expect("decode"));
        let out = body(tool.execute(json!({ "key": "k1" })).await);
        let report = status(&home, &query, reader.as_ref())
            .await
            .expect("status");
        assert_eq!(as_result_text(&out), render_result(&report), "{answer}");
    }
    assert_eq!(tc.seen().len(), 1, "no second dispatch");
}

/// Why: #12797 — a key whose dispatch outcome is unknown holds no result:
/// the tool says `outcome_unknown`, as `ta handoff --result` does, never
/// `not finished`, and reads no target.
/// Test: itself.
#[tokio::test]
async fn an_outcome_unknown_key_reads_as_that_state_not_not_finished() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    std::fs::create_dir_all(home.stores_dir()).expect("stores");
    std::fs::write(
        Ledger::path_for(&home),
        "{\"kind\":\"intent\",\"v\":1,\"key\":\"crashed\",\"at\":\"t\",\"target\":\"tc\",\"task\":\"x\"}\n",
    )
    .expect("write");
    let reader = Arc::new(FakeReader::default());
    let tool = HandoffStatusTool::with_reader(home.clone(), reader.clone());

    let out = body(tool.execute(json!({ "key": "crashed" })).await);
    assert_eq!(out["ledger"], "outcome_unknown", "{out}");
    assert_eq!(out["state"], "outcome_unknown", "{out}");
    assert_eq!(out["result"], "no result", "{out}");
    let report = status(&home, &StatusQuery::Key("crashed".into()), reader.as_ref())
        .await
        .expect("status");
    // #13604: `--result` adds a note line; the tool's reply does not change.
    assert_eq!(
        format!("{}note: {NO_LINKED_SESSION}\n", as_result_text(&out)),
        render_result(&report)
    );
    assert!(reader.reads().is_empty(), "no target read");
}

/// Why: #13604 — an outcome_unknown key with no handle whose managed session
/// cannot be read is `unavailable`, as `ta handoff --result` says, and the
/// reply holds no socket path.
/// Test: itself.
#[tokio::test]
async fn an_outcome_unknown_key_whose_target_cannot_be_read_is_unavailable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    std::fs::create_dir_all(home.stores_dir()).expect("stores");
    std::fs::write(
        Ledger::path_for(&home),
        "{\"kind\":\"intent\",\"v\":1,\"key\":\"lost\",\"at\":\"t\",\"target\":\"tc\",\"task\":\"x\",\"managed_session_id\":\"m-1\"}\n",
    )
    .expect("write");
    let reader = Arc::new(FakeReader::default());
    let tool = HandoffStatusTool::with_reader(home.clone(), reader.clone());

    let out = body(tool.execute(json!({ "key": "lost" })).await);
    assert_eq!(out["ledger"], "outcome_unknown", "{out}");
    assert_eq!(out["state"], "unavailable", "{out}");
    assert!(!out.to_string().contains("tcode.sock"), "{out}");
    let report = status(&home, &StatusQuery::Key("lost".into()), reader.as_ref())
        .await
        .expect("status");
    assert!(
        render_result(&report).starts_with("state unavailable: "),
        "{report:?}"
    );
}

/// Why: #12797 — a cancelled key holds no result. The tool reports it as
/// `cancelled` with `no result`, whatever the target still says, and agrees
/// with `ta handoff --result` (`render_result`), through the one shared
/// `no_result` check.
/// Test: itself.
#[test]
fn a_cancelled_key_reads_as_cancelled_with_no_result() {
    for (state, finished) in [
        (Some("cancelled"), Some(true)),
        (Some("running"), Some(false)),
        (None, None),
    ] {
        let report = report(LedgerState::Cancelled, state, finished, None, None);
        let out = reply(&report);
        assert_eq!(out["ledger"], "cancelled", "{out}");
        assert_eq!(out["state"], "cancelled", "{out}");
        assert_eq!(out["result"], "no result", "{out}");
        assert_eq!(
            as_result_text(&out),
            render_result(&report),
            "{out} for target state {state:?}"
        );
    }
}

/// The bytes of both handoff ledgers, `None` where a file is absent.
fn ledgers(home: &AssistantHome) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let read = |p: PathBuf| std::fs::read(p).ok();
    (
        read(Approvals::path_for(home)),
        read(Ledger::path_for(home)),
    )
}

/// Why: AC3 — a later owner turn asking a keyed task's state is offered the
/// tool and its prompt passage, and the call answers from the ledger; asked
/// twice, nothing is proposed or dispatched and neither ledger changes.
/// Test: itself.
#[tokio::test]
async fn a_later_turn_reads_a_keyed_handoffs_state_without_proposing_again() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    propose(
        &home,
        None,
        Target::Architect,
        Some(KEY),
        "build the parser",
    )
    .await
    .expect("propose");
    let before = ledgers(&home);
    assert!(before.1.is_none(), "nothing dispatched yet");
    let question = format!("What is the state of the task with key {KEY}?");

    for round in 0..2 {
        let llm = Arc::new(Scripted::new(vec![
            tool_call(HANDOFF_STATUS_TOOL_NAME, json!({ "key": KEY })),
            text("That task is not finished yet."),
        ]));
        let answer = AskEngine::new(home.clone(), llm.clone())
            .with_mcp_config(empty_servers(&tmp))
            .with_origin(Some(AskOrigin::Cli))
            .ask(&question)
            .await
            .expect("the ask answers");
        assert!(answer.contains("not finished"), "round {round}: {answer}");

        let requests = llm.requests();
        let offered: Vec<String> = requests[0]
            .tools
            .iter()
            .flatten()
            .map(|t| t.function.name.clone())
            .collect();
        assert!(
            offered.iter().any(|n| n == HANDOFF_STATUS_TOOL_NAME),
            "round {round}: {offered:?}"
        );
        let system = requests[0].messages[0].content.clone().unwrap_or_default();
        assert!(system.contains(HANDOFF_STATUS_TOOL_NAME), "{system}");
        let result = requests[1]
            .messages
            .iter()
            .find(|m| m.role == "tool")
            .and_then(|m| m.content.clone())
            .expect("tool reply");
        let body: Value = serde_json::from_str(fenced_body(&result))
            .unwrap_or_else(|e| panic!("round {round}: {e}: {result}"));
        assert_eq!(body["key"], KEY);
        assert_eq!(body["state"], "proposed");
        assert_eq!(body["result"], NOT_FINISHED);
        assert_eq!(ledgers(&home), before, "round {round}: a ledger changed");
    }
    let proposals = Approvals::open(&Approvals::path_for(&home))
        .await
        .expect("approvals")
        .proposals();
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[KEY].decision, None);
}

/// The sorted tool names the production registry holds for a turn.
fn names_for(origin: Option<AskOrigin>, thread: Option<Origin>) -> Vec<String> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let turn = AboutTurn {
        origin,
        thread_origin: thread,
        ..AboutTurn::default()
    };
    let tools = build_registry_bound(&home, &McpToolSet::default(), unbound(), turn, "ta-ask:t");
    tool_names(&tools.registry)
}

/// Why: AC4 — owner-only: every Full-scope turn holds the tool, as it holds
/// `propose_handoff`; a chat, event, unknown-origin or no-origin turn, and
/// any turn in an event thread, is neither offered it nor told about it. It
/// is not classed as a read, so the read-only cut drops it, nor as acting.
/// Test: itself.
#[tokio::test]
async fn only_an_owner_turn_is_offered_handoff_status() {
    let has = |names: &[String]| names.iter().any(|n| n == HANDOFF_STATUS_TOOL_NAME);
    for origin in [
        AskOrigin::Cli,
        AskOrigin::Mcp,
        AskOrigin::Plan,
        AskOrigin::ChatOwner,
    ] {
        assert!(has(&names_for(Some(origin), None)), "{origin:?}");
    }
    for origin in [
        Some(AskOrigin::Chat),
        Some(AskOrigin::Event),
        Some(AskOrigin::Unknown),
        None,
    ] {
        assert!(!has(&names_for(origin, None)), "{origin:?}");
    }
    assert!(!has(&names_for(Some(AskOrigin::Cli), Some(Origin::Event))));
    assert!(!is_read_class(HANDOFF_STATUS_TOOL_NAME));
    assert!(!is_acting_class(HANDOFF_STATUS_TOOL_NAME));

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let instructions = home.read_instructions().expect("instructions");
    let chat = turn_prompt(&home, &instructions, Some(AskOrigin::Chat), &[]);
    assert!(!chat.contains(HANDOFF_STATUS_TOOL_NAME), "{chat}");
    let cli = turn_prompt(&home, &instructions, Some(AskOrigin::Cli), &[]);
    assert!(cli.contains(HANDOFF_STATUS_TOOL_NAME), "{cli}");
}
