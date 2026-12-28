//! The read-only registry, `okg_search` (#11650) and `propose_handoff`
//! (#12453).
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{Scripted, empty_servers, instance, text, tool_call, tool_names, unbound};
use crate::ask::agenda_tool::AGENDA_TOOL_NAME;
use crate::ask::availability_tool::AVAILABILITY_TOOL_NAME;
use crate::ask::conflicts::CONFLICTS_TOOL_NAME;
use crate::ask::invite::{COPY_TOOL_NAME, FIND_TOOL_NAME};
use crate::ask::memory_write::MEMORY_WRITE_TOOLS;
use crate::ask::okg_search::OkgSearchTool;
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::propose_handoff::ProposeHandoffTool;
use crate::ask::tools::{
    REASON_PATH_ARG, REASON_SENDS, REASON_UNLISTED, REASON_WRITES, build_registry, classify,
    is_read_only, read_only_view,
};
use crate::ask::{
    ABOUT_ME_TOOL_NAME, AskEngine, AskOrigin, Exclusion, OKG_SEARCH_TOOL_NAME,
    PROPOSE_HANDOFF_TOOL_NAME, SAVE_MARKDOWN_TOOL_NAME, WEB_SEARCH_TOOL_NAME,
};
use crate::assistants::AssistantHome;
use crate::handoff::Ledger;
use crate::handoff::approvals::Approvals;

/// trusty-code's coding and harness tools; none may reach an ask.
const CODING_TOOLS: &[&str] = &[
    "bash",
    "read_file",
    "write_file",
    "write_files",
    "edit",
    "glob",
    "grep",
    "list_dir",
    "delegate_to_agent",
    "finish_task",
    "todo_write",
    "use_skill",
    "set_goal",
    "clear_goal",
    "recall_session",
    "search_code",
];

/// Tools a live catalog can carry, kept by the allowlist.
const KEPT: &[&str] = &[
    "mcp__trusty-search__search",
    "mcp__trusty-memory__memory_recall",
    "mcp__gworkspace__search_gmail_messages",
    "mcp__trusty-mpm__session_status",
    // #12453: a Slack read tool, registered wrapped.
    "mcp__slack-mcp__slack_read_channel",
    // #13127: kept by name; `GwScopedTool` runs its `list` action only.
    "mcp__gworkspace__manage_events",
];

/// Tools whose schema takes a local path, or whose server cannot be audited
/// (#11650 fix round). None may be registered.
const PATH_OR_UNAUDITED: &[(&str, &str)] = &[
    ("mcp__gworkspace__get_drive_file_content", REASON_WRITES),
    ("mcp__gworkspace__download_gmail_attachment", REASON_WRITES),
    ("mcp__trusty-search__search_similar", REASON_PATH_ARG),
    ("mcp__granola-notes__granola_search", REASON_UNLISTED),
    ("mcp__granola-notes__granola_get", REASON_UNLISTED),
    ("mcp__granola-notes__granola_list_recent", REASON_UNLISTED),
];

/// Tools a live catalog can carry, excluded, with the reason.
const EXCLUDED: &[(&str, &str)] = &[
    ("mcp__gworkspace__compose_email", REASON_SENDS),
    ("mcp__gworkspace__modify_gmail_messages", REASON_WRITES),
    ("mcp__trusty-mpm__session_send", REASON_SENDS),
    ("mcp__trusty-mpm__agent_delegate", REASON_SENDS),
    ("mcp__trusty-memory__memory_remember", REASON_WRITES),
    ("mcp__trusty-memory__kg_assert", REASON_WRITES),
    ("mcp__trusty-memory__memory_send_message", REASON_SENDS),
    ("mcp__trusty-search__chat", REASON_SENDS),
    ("mcp__trusty-search__reindex", REASON_WRITES),
    ("mcp__trusty-search__delete_index", REASON_WRITES),
    // #12453: only the seven Slack reads are kept.
    ("mcp__slack-mcp__slack_send_message", REASON_SENDS),
    ("mcp__slack-mcp__slack_read_canvas", REASON_UNLISTED),
    ("mcp__slack-mcp__slack_schedule_message", REASON_UNLISTED),
    ("mcp__slack-mcp__slack_add_reaction", REASON_WRITES),
    ("mcp__slack-mcp__slack_list_users", REASON_UNLISTED),
    // A server the allowlist does not name, and a renamed one.
    ("mcp__example-memory__recall", REASON_UNLISTED),
    ("mcp__search__search", REASON_UNLISTED),
    ("mcp__gworkspace__ping", REASON_UNLISTED),
    ("mcp__trusty-mpm__console_metrics", REASON_UNLISTED),
];

fn catalog() -> Vec<String> {
    KEPT.iter()
        .copied()
        .chain(EXCLUDED.iter().chain(PATH_OR_UNAUDITED).map(|(t, _)| *t))
        .map(str::to_string)
        .collect()
}

#[test]
fn the_catalog_split_lists_every_exclusion() {
    let (kept, excluded) = classify(&catalog());
    assert_eq!(kept, KEPT);
    let expected: Vec<Exclusion> = EXCLUDED
        .iter()
        .chain(PATH_OR_UNAUDITED)
        .map(|(tool, reason)| Exclusion {
            tool: tool.to_string(),
            reason,
        })
        .collect();
    assert_eq!(excluded, expected);
}

#[test]
fn path_argument_tools_are_never_registered() {
    let mut scratch = ToolRegistry::new();
    for (name, _) in PATH_OR_UNAUDITED {
        assert!(!is_read_only(name), "{name} is on the allowlist");
        scratch.register(Arc::new(Named(name.to_string())));
    }
    let loaded: Vec<String> = PATH_OR_UNAUDITED
        .iter()
        .map(|(t, _)| t.to_string())
        .collect();
    let (view, excluded) =
        read_only_view(&scratch, &loaded, &unbound(), "izzie", Ok("izzie".into()));
    assert!(tool_names(&view).is_empty(), "{:?}", tool_names(&view));
    let reasons: Vec<(&str, &str)> = excluded
        .iter()
        .map(|e| (e.tool.as_str(), e.reason))
        .collect();
    assert_eq!(reasons, PATH_OR_UNAUDITED);
}

/// A stand-in for a bridged MCP tool; only its name matters here.
struct Named(String);

#[async_trait]
impl ToolExecutor for Named {
    fn name(&self) -> &str {
        &self.0
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.0, "parameters": {} } })
    }
    async fn execute(&self, _args: Value) -> ToolResult {
        ToolResult::ok("")
    }
}

#[test]
fn gating_drops_write_and_send_tools_from_a_registry() {
    let mut scratch = ToolRegistry::new();
    for name in catalog()
        .into_iter()
        .chain(CODING_TOOLS.iter().map(|t| t.to_string()))
    {
        scratch.register(Arc::new(Named(name)));
    }
    let (view, _) = read_only_view(
        &scratch,
        &catalog(),
        &unbound(),
        "izzie",
        Ok("izzie".into()),
    );
    let mut expected: Vec<String> = KEPT.iter().map(|t| t.to_string()).collect();
    expected.sort();
    assert_eq!(tool_names(&view), expected);
}

/// The ask registry's native tools, sorted. See #12453: the conflict tool is
/// registered; `workspace_edit` is not. #12921: the own calendar and task
/// tools are not, nor is `send_email`, with no `[grants]` row (`write_grants_tests`). #12832:
/// `save_markdown` is. #12974: both invite tools are.
const ASK_NATIVE_TOOLS: &[&str] = &[
    // #12945: the read-only `about_me`, registered inside the gate.
    ABOUT_ME_TOOL_NAME,
    // #13773: the free-slot read, registered with no grant.
    AVAILABILITY_TOOL_NAME,
    CONFLICTS_TOOL_NAME,
    // #12974: the invite read and its approval-gated private copy.
    COPY_TOOL_NAME,
    FIND_TOOL_NAME,
    // #12797: the owner's read of a keyed handoff's state.
    crate::ask::tools::handoff_status_tool::HANDOFF_STATUS_TOOL_NAME,
    OKG_SEARCH_TOOL_NAME,
    PROPOSE_HANDOFF_TOOL_NAME,
    // #12832 crit 7: the read of a saved file, offered beside `save_markdown`.
    "read_saved_markdown",
    SAVE_MARKDOWN_TOOL_NAME,
    // #13783: the agenda read, registered with no grant.
    AGENDA_TOOL_NAME,
    // #12453: the read-only `service_directory`, registered inside the gate.
    "service_directory",
    // #13437: the read-only native task lists.
    crate::tasks::TASK_LISTS_TOOL_NAME,
    // #13773: overlap and duration minutes; pure, registered with no grant.
    crate::ask::time_overlap::TIME_OVERLAP_TOOL_NAME,
    WEB_SEARCH_TOOL_NAME,
];

/// The tools an owner (`cli`) ask holds over an empty MCP set, sorted:
/// [`ASK_NATIVE_TOOLS`] and the own-palace memory tools (#12453 M47).
fn owner_native_tools() -> Vec<String> {
    let mut names: Vec<String> = ASK_NATIVE_TOOLS
        .iter()
        .chain(MEMORY_WRITE_TOOLS)
        .map(|name| name.to_string())
        .collect();
    names.sort();
    names
}

/// Why: #12453 AC4 — the registry admits the native `propose_handoff`,
/// `send_email` (approval-gated, see `mail_tests`) and the read-only
/// `web_search`, and no coding tool and no MCP write or send tool;
/// #12832 — the one file write is `save_markdown`. #12975: an owner turn,
/// so it names its origin; no origin is read-only.
/// Test: itself.
#[tokio::test]
async fn the_registry_holds_no_coding_write_or_send_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let servers = empty_servers(&tmp);

    let set = McpToolSet::load_at(&servers, home.path()).await;
    let tools = build_registry(&home, &set, AskOrigin::Cli, "ta-ask:izzie");
    assert_eq!(tool_names(&tools.registry), owner_native_tools());

    // What the model is actually offered on an ask.
    let llm = Arc::new(Scripted::new(vec![text("ok")]));
    AskEngine::new(home, llm.clone())
        .with_mcp_config(servers)
        .with_origin(Some(AskOrigin::Cli))
        .ask("hello")
        .await
        .unwrap();
    let mut offered: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect();
    offered.sort();
    assert_eq!(offered, owner_native_tools());
    for name in &offered {
        assert!(!CODING_TOOLS.contains(&name.as_str()), "{name}");
        assert!(!EXCLUDED.iter().any(|(t, _)| t == name), "{name}");
    }
}

/// Give `home` a `config.toml` whose `project_dir` is a fresh directory.
fn with_project(home: &AssistantHome) -> tempfile::TempDir {
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        home.config_path(),
        format!(
            "id = \"assistant\"\nproject_dir = \"{}\"\n",
            project.path().display()
        ),
    )
    .unwrap();
    project
}

/// Why: #12453 AC1 — an ask whose model calls `propose_handoff` records one
/// pending proposal, returns its key and the approve line, and hands nothing
/// off: the handoff ledger does not exist afterwards.
/// Test: itself.
#[tokio::test]
async fn propose_handoff_writes_only_a_pending_proposal() {
    // #12453: the ask path reads $HOME through isolation::user_home; hold the lock.
    let _home_lock = crate::test_env::lock_home();
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let _project = with_project(&home);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            PROPOSE_HANDOFF_TOOL_NAME,
            json!({ "task": "add a retry to the fetcher", "key": "k-1" }),
        ),
        text("proposed"),
    ]));
    AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        // #12975: `propose_handoff` is an owner-turn tool; no origin reads only.
        .with_origin(Some(AskOrigin::Cli))
        .ask("please get the fetcher fixed")
        .await
        .unwrap();

    let reply = llm.requests()[1]
        .messages
        .iter()
        .find(|m| m.role == "tool")
        .and_then(|m| m.content.clone())
        .expect("tool reply");
    let body: Value = serde_json::from_str(&reply).unwrap_or_else(|e| panic!("{e}: {reply}"));
    assert_eq!(body["status"], "pending_approval");
    assert_eq!(body["key"], "k-1");
    assert_eq!(body["target"], "tc");
    assert_eq!(
        body["approve_command"],
        format!("ta approve {} k-1", home.id())
    );

    assert!(
        !Ledger::path_for(&home).exists(),
        "the handoff ledger was touched before `ta approve`"
    );
    let proposals = Approvals::open(&Approvals::path_for(&home))
        .await
        .unwrap()
        .proposals();
    assert_eq!(proposals.len(), 1);
    let proposal = &proposals["k-1"];
    assert_eq!(proposal.task, "add a retry to the fetcher");
    assert_eq!(proposal.decision, None);
}

/// Why: #12453 AC3 — with no `project_dir` the tool records nothing.
/// Test: itself.
#[tokio::test]
async fn propose_handoff_refuses_an_unset_project_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    // See #12453: a temp user home, never `$HOME`.
    let tool = ProposeHandoffTool::new(home.clone(), Some(tmp.path().to_path_buf()));
    match tool
        .execute(json!({ "task": "do it", "target": "tm" }))
        .await
    {
        ToolResult::Error { message, .. } => {
            assert!(message.contains("no project_dir"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    assert!(!Approvals::path_for(&home).exists());
    assert!(!Ledger::path_for(&home).exists());
}

/// Why: #12975 — an approved-action run proposes nothing in either store.
/// A `propose_handoff` call inside a turn marked by `for_approved_run` is
/// refused with the approval store's reason, and the handoff store stays
/// absent: no file, no pending proposal.
/// Test: itself.
#[tokio::test]
async fn propose_handoff_refuses_an_approved_run() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let tool = ProposeHandoffTool::new(home.clone(), None);
    let args = json!({ "task": "add a retry", "target": "architect", "key": "a-1" });
    let turn = engine_turn(&format!("ta-ask:{}", home.id()), None)
        .with_origin(Some(AskOrigin::Cli))
        .for_approved_run();
    match in_turn(turn, tool.execute(args)).await {
        ToolResult::Error { message, .. } => {
            assert!(message.contains("already approved"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    assert!(!Approvals::path_for(&home).exists());
    assert!(!Ledger::path_for(&home).exists());
}

/// Why: #12453 M22 — an `architect` proposal needs no `project_dir`, writes
/// one pending proposal, and the same key again records nothing new and
/// says so; nothing is sent from the ask path.
/// Test: itself.
#[tokio::test]
async fn propose_handoff_to_the_architect_needs_no_project_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let tool = ProposeHandoffTool::new(home.clone(), None);
    let args = json!({ "task": "add a retry", "target": "architect", "key": "a-1" });
    let body = |result: ToolResult| match result {
        ToolResult::Success { text, .. } => serde_json::from_str::<Value>(&text).unwrap(),
        other => panic!("{other:?}"),
    };
    let first = body(tool.execute(args.clone()).await);
    assert_eq!(first["status"], "pending_approval");
    assert_eq!(first["target"], "architect");
    assert!(first["project_dir"].is_null());
    assert!(
        first["note"]
            .as_str()
            .unwrap()
            .contains("did not do the work")
    );
    let again = body(tool.execute(args).await);
    assert_eq!(again["status"], "already_proposed");

    assert!(!Ledger::path_for(&home).exists());
    let proposals = Approvals::open(&Approvals::path_for(&home))
        .await
        .unwrap()
        .proposals();
    assert_eq!(proposals.len(), 1);
    let envelope = proposals["a-1"].architect.as_ref().expect("envelope");
    assert_eq!(envelope.origin.thread_id, format!("ta-ask:{}", home.id()));
    assert_eq!(proposals["a-1"].decision, None);
}

/// Why: #12453 M22 item 4 — the assistant says it did not do the work
/// (#12832: the request is proposed, awaiting approval, not handed off),
/// coding requests default to Trusty Code, and the shipped templates
/// still say the assistant is not a coder.
/// Test: itself.
#[test]
fn the_system_prompt_says_a_handoff_is_not_doing_the_work() {
    let tmp = tempfile::tempdir().unwrap();
    let prompt = crate::ask::system_prompt(&instance(&tmp), "be brief");
    assert!(prompt.contains("target `tc` for Trusty Code"), "{prompt}");
    assert!(prompt.contains("target `architect`"), "{prompt}");
    // #12832: proposed and awaiting approval, never "handed off".
    assert!(
        prompt.contains("proposed and awaiting their approval"),
        "{prompt}"
    );
    assert!(prompt.contains("did not do the work yourself"), "{prompt}");
    assert!(!prompt.contains("you handed the request off"), "{prompt}");
    for template in [
        include_str!("../../assistants/templates/cto.md"),
        include_str!("../../assistants/templates/personal.md"),
    ] {
        assert!(template.contains("not a coder"));
    }
}

/// Why: #12981 — asked for live train times, an assistant without a train
/// tool answered from a web search and never said it had no train tool.
/// What: the composed prompt of a home without skills carries the rule; in a
/// home holding the Metro-North skill the rule comes before the skill's own
/// instructions, so the skill is not overruled.
/// Test: itself.
#[test]
fn the_system_prompt_says_when_it_has_no_tool() {
    const RULE: &str = "When the user asks for something that needs a dedicated tool you do \
         not have (for example live train times), say plainly 'I have no tool for that' before \
         offering alternatives. A web search is not a substitute for live data.\n";
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let prompt = crate::ask::system_prompt(&home, "be brief");
    assert!(prompt.contains(RULE), "{prompt}");

    let unit = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/agents/trusty-agents/agents/izzie/skills/metro-north");
    let dir = home.path().join("skills").join("metro-north");
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["skill.toml", "instructions.md"] {
        std::fs::copy(unit.join(file), dir.join(file)).unwrap();
    }
    let prompt = crate::ask::system_prompt(&home, "be brief");
    let rule = prompt.find(RULE).expect("rule");
    let skill = prompt.find("Skill `metro-north`").expect("skill section");
    assert!(rule < skill, "{prompt}");
}

#[tokio::test]
async fn okg_search_finds_lines_under_the_okg_only() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let okg = home.okg_dir();
    std::fs::create_dir_all(okg.join("people")).unwrap();
    std::fs::write(okg.join("people/jane.md"), "# Jane\nCFO is Jane Doe.\n").unwrap();
    std::fs::write(okg.join("people/skip.bin"), "CFO in a binary file\n").unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("leak.md"), "CFO outside the OKG\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, okg.join("link")).unwrap();

    let tool = OkgSearchTool::new(&okg);
    match tool.execute(json!({ "query": "cfo" })).await {
        ToolResult::Success { text, .. } => {
            assert_eq!(text, "people/jane.md:2: CFO is Jane Doe.");
        }
        other => panic!("{other:?}"),
    }
    match tool.execute(json!({ "query": "nobody" })).await {
        ToolResult::Success { text, .. } => assert!(text.starts_with("no matches")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn okg_search_rejects_an_empty_query() {
    let tmp = tempfile::tempdir().unwrap();
    let tool = OkgSearchTool::new(instance(&tmp).okg_dir());
    for args in [json!({}), json!({ "query": "  " })] {
        assert!(tool.execute(args).await.is_error());
    }
    let missing = OkgSearchTool::new(tmp.path().join("no-such-okg"));
    assert!(missing.execute(json!({ "query": "x" })).await.is_error());
}

/// #11650 item 5: an unreadable path is reported; with no hits the result is
/// an error, never "no matches".
#[tokio::test]
async fn okg_search_reports_unreadable_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = instance(&tmp).okg_dir();
    std::fs::create_dir_all(&okg).unwrap();
    std::fs::write(okg.join("bad.md"), b"CFO \xff\xfe not utf-8\n").unwrap();
    let tool = OkgSearchTool::new(&okg);

    let result = tool.execute(json!({ "query": "cfo" })).await;
    match &result {
        ToolResult::Error { .. } => {}
        other => panic!("an unread file must not read as no matches: {other:?}"),
    }
    let text = format!("{result:?}");
    assert!(text.contains("bad.md"), "{text}");
    assert!(!text.contains("no matches in this"), "{text}");

    // With a hit elsewhere the hits come back, plus a note naming the path.
    std::fs::write(okg.join("good.md"), "CFO is Jane.\n").unwrap();
    match tool.execute(json!({ "query": "cfo" })).await {
        ToolResult::Success { text, .. } => {
            assert!(text.starts_with("good.md:1: CFO is Jane."), "{text}");
            assert!(text.contains("could not be read: bad.md"), "{text}");
        }
        other => panic!("{other:?}"),
    }
}

/// #11650 item 5: the search reads at most `MAX_FILES_SCANNED` files and
/// says it stopped. #13620: the files are the index's hits, here an index
/// that returns every file whatever `top_k` asks.
#[tokio::test]
async fn okg_search_stops_at_the_scan_budget() {
    use crate::ask::okg_index::seam;
    use crate::ask::okg_search::MAX_FILES_SCANNED;

    let tmp = tempfile::tempdir().unwrap();
    let okg = instance(&tmp).okg_dir();
    std::fs::create_dir_all(&okg).unwrap();
    for i in 0..MAX_FILES_SCANNED {
        std::fs::write(okg.join(format!("a{i:05}.md")), "filler\n").unwrap();
    }
    // Sorted last, so only a read past the budget would find it.
    std::fs::write(okg.join("z-last.md"), "CFO is Jane.\n").unwrap();
    let all: Vec<Value> = seam::indexed(&okg)
        .into_iter()
        .map(|rel| json!({ "file": rel }))
        .collect();
    let root = okg.clone();
    let answer: seam::Answer = Arc::new(move |method: &str, _: &Value| -> Result<Value, String> {
        match method {
            "search.index.status" => Ok(json!({ "root_path": &root, "status": "ready" })),
            _ => Ok(json!({ "results": &all })),
        }
    });
    seam::bind(&okg, seam::Backend::Custom(answer));

    match OkgSearchTool::new(&okg)
        .execute(json!({ "query": "cfo" }))
        .await
    {
        ToolResult::Success { text, .. } => {
            assert!(text.starts_with("no matches"), "{text}");
            assert!(
                text.contains(&format!("stopped after {MAX_FILES_SCANNED} files")),
                "{text}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn code_command_proposes_once_and_status_only_reads() {
    use crate::ask::owner_turns::{WINDOW_FORMAT_NOTE, WINDOW_NAME_REQUEST};
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let _project = with_project(&home);
    let llm = Arc::new(Scripted::new(vec![]));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::ChatOwner));
    let question = format!("/code add retry\nwith tests{WINDOW_FORMAT_NOTE}{WINDOW_NAME_REQUEST}");
    let answer = engine.ask(&question).await.unwrap();
    let path = Approvals::path_for(&home);
    let proposals = Approvals::open(&path).await.unwrap().proposals();
    assert_eq!(proposals.len(), 1);
    let (key, proposal) = proposals.iter().next().unwrap();
    assert_eq!(proposal.target, crate::handoff::Target::Tc);
    assert_eq!(proposal.task, "add retry\nwith tests");
    assert_eq!(proposal.decision, None);
    assert!(
        answer.contains(&format!("ta approve {} {key}", home.id())),
        "{answer}"
    );
    let before = std::fs::read(&path).unwrap();
    let status = engine.ask(&format!("/code-status {key}")).await.unwrap();
    assert!(status.contains("awaiting your approval"), "{status}");
    assert_eq!(before, std::fs::read(&path).unwrap());
    assert!(llm.requests().is_empty());
    assert!(!Ledger::path_for(&home).exists());
}

#[tokio::test]
async fn code_command_refuses_indirect_or_unverified_turns() {
    use crate::ask::AskKind;
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let _project = with_project(&home);
    let llm = Arc::new(Scripted::new(vec![]));
    // See #12453: every origin but the owner's two channels, and no origin at all.
    for (origin, kind) in [
        (Some(AskOrigin::Chat), AskKind::Ask),
        (Some(AskOrigin::Event), AskKind::Ask),
        (Some(AskOrigin::Plan), AskKind::Ask),
        (Some(AskOrigin::Mcp), AskKind::Ask),
        (Some(AskOrigin::HandoffFinished), AskKind::Ask),
        (Some(AskOrigin::Unknown), AskKind::Ask),
        (None, AskKind::Ask),
        (Some(AskOrigin::ChatOwner), AskKind::Digest),
    ] {
        let engine = AskEngine::new(home.clone(), llm.clone())
            .with_mcp_config(empty_servers(&tmp))
            .with_origin(origin)
            .with_kind(kind);
        for command in ["/code fix this", "/code-status test"] {
            let answer = engine.ask(command).await.unwrap();
            assert!(answer.contains("verified owner"), "{answer}");
        }
    }
    assert!(llm.requests().is_empty());
    assert!(!Approvals::path_for(&home).exists());
    assert!(!Ledger::path_for(&home).exists());
}

/// Why: #12453 — `/code` from the owner names why a project_dir that is not
/// an isolated coding directory gets no proposal.
/// Test: itself.
#[tokio::test]
async fn code_command_names_a_project_dir_that_is_not_isolated() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let gone = tmp.path().join("gone");
    std::fs::write(
        home.config_path(),
        format!("id = \"assistant\"\nproject_dir = \"{}\"\n", gone.display()),
    )
    .unwrap();
    let llm = Arc::new(Scripted::new(vec![]));
    let engine = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::ChatOwner));
    let answer = engine.ask("/code fix this").await.unwrap();
    assert!(answer.contains("Nothing was proposed"), "{answer}");
    assert!(answer.contains("is not usable"), "{answer}");
    assert!(llm.requests().is_empty());
    assert!(!Approvals::path_for(&home).exists());
}
