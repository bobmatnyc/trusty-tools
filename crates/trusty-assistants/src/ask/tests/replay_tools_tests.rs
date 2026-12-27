//! The tools a replay shows and the verdict on the model's choice (#14169).
//!
//! Why: the word score cannot tell a right tool call from none, and a model
//! can only choose a tool it sees.
//! What: a home with the write grants and MCP servers of a full assistant,
//! every server a script that leaves a mark when it starts; the model is the
//! scripted adapter. All questions, names and addresses are invented.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::mcp_startup_tests::{counting_server, spawn_count};
use super::replay_local_tests::harness;
use super::replay_tests::{seed, snapshot};
use super::{Scripted, bound_to, empty_servers, instance, text, tool_call};
use crate::ask::replay::{
    ProposalStore, ProposedActions, REFUSED_IN_REPLAY, ReplayCase, ReplayError, ReplaySummary,
    ReplayVerdict, ToolChoice, ToolExpectation, ToolVerdict,
};
use crate::ask::{AskEngine, AskOrigin, TurnLog, TurnRecord};
use crate::assistants::AssistantHome;

const GMAIL_SEARCH: &str = "mcp__gworkspace__search_gmail_messages";
const SLACK_SEARCH: &str = "mcp__slack-mcp__slack_search_messages";
const SESSIONS: &str = "mcp__trusty-mpm__session_list";

/// Drops every proposal.
struct NoStore;

impl ProposalStore for NoStore {
    fn store(&self, _: &ReplayCase, _: &ProposedActions) -> Result<(), String> {
        Ok(())
    }
}

/// What the tests read of a scored replay.
#[derive(Debug)]
struct Scored {
    choice: Option<ToolChoice>,
    missing: Vec<String>,
    proposed: ProposedActions,
    score: f64,
}

/// Append `extra` to `home`'s `config.toml`.
fn configure(home: &AssistantHome, extra: &str) {
    let seeded = std::fs::read_to_string(home.config_path()).unwrap_or_default();
    std::fs::write(home.config_path(), format!("{seeded}\n{extra}")).expect("write config.toml");
}

/// A home whose config opts in to every write tool.
fn full_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    configure(
        &home,
        "[gworkspace]\naccount = \"synthetic\"\n\n\
         [grants]\nown_tasks = \"free\"\nown_calendar = \"free\"\nsend_email = \"approve\"\n\n\
         [write_classes]\ngmail_draft = \"free\"\ndrive_create = \"approve\"\n\
         gmail_archive = \"approve\"\nworkspace_edit.append_doc = \"approve\"\n",
    );
    home
}

/// List the shared slack server in `home`'s own `[mcp]` table; a live ask
/// starts it for no other home.
fn own_slack(home: &AssistantHome, dir: &Path) {
    configure(
        home,
        &format!(
            "[[mcp.servers]]\nname = \"slack-mcp\"\n[mcp.servers.transport]\n\
             type = \"stdio\"\ncommand = {:?}\n",
            dir.join("slack-mcp.sh").display().to_string()
        ),
    );
}

/// A `servers.toml` of `names`, each a script that marks `spawns` when it
/// starts; the search server names its index.
fn marked_servers(dir: &Path, names: &[&str]) -> (PathBuf, PathBuf) {
    let spawns = dir.join("spawns");
    let mut toml = String::new();
    for name in names {
        let script = dir.join(format!("{name}.sh"));
        let body = counting_server(&spawns, "any", 0);
        trusty_common::exec_stub::write_executable(&script, &body).expect("write stub");
        toml.push_str(&format!(
            "[[servers]]\nname = {name:?}\n[servers.transport]\ntype = \"stdio\"\n\
             command = {:?}\nargs = [\"serve\", \"--index\", \"synthetic\"]\n",
            script.display().to_string()
        ));
    }
    let path = dir.join("listed-servers.toml");
    std::fs::write(&path, toml).expect("write servers");
    (path, spawns)
}

const SERVERS: &[&str] = &[
    "gworkspace",
    "trusty-search",
    "trusty-memory",
    "slack-mcp",
    "trusty-mpm",
];

/// Replay turn `index` of `home` with `expect` and the servers of `servers`.
async fn replay(
    home: &AssistantHome,
    llm: &Arc<Scripted>,
    servers: &Path,
    index: usize,
    expect: Option<ToolExpectation>,
) -> Result<Scored, ReplayError> {
    let case = ReplayCase {
        index,
        needs: Vec::new(),
        expect,
    };
    match harness(home, llm)
        .listing(servers)
        .replay(&case, &NoStore)
        .await?
    {
        ReplayVerdict::Scored {
            proposed,
            score,
            choice,
            missing,
            ..
        } => Ok(Scored {
            choice,
            missing,
            proposed,
            score,
        }),
        other => panic!("not scored: {other:?}"),
    }
}

/// A model that answers with `call`, if any, then only with text; the spare
/// texts serve a turn the engine asks again.
fn model(call: Option<(&str, Value)>) -> Arc<Scripted> {
    let mut replies: Vec<_> = call
        .map(|(name, args)| tool_call(name, args))
        .into_iter()
        .collect();
    replies.extend((0..5).map(|_| text("A synthetic answer.")));
    Arc::new(Scripted::new(replies))
}

/// The tools the first model request offered, as JSON, sorted by name.
fn offered(llm: &Scripted) -> Vec<Value> {
    let first = llm.requests().into_iter().next().expect("a model request");
    let mut tools: Vec<Value> = first
        .tools
        .unwrap_or_default()
        .iter()
        .map(|t| serde_json::to_value(&t.function).expect("json"))
        .collect();
    for tool in &mut tools {
        // The prompt cache mark follows the model in use; it is no part of the tool.
        tool.as_object_mut()
            .expect("an object")
            .remove("cache_control");
    }
    tools.sort_by_key(|t| t["name"].as_str().map(str::to_string));
    tools
}

fn expects(any_of: Value) -> Option<ToolExpectation> {
    Some(serde_json::from_value(json!({ "any_of": any_of })).expect("expectation"))
}

fn named<'a>(tools: &'a [Value], name: &str) -> &'a Value {
    tools
        .iter()
        .find(|t| t["name"] == name)
        .unwrap_or_else(|| panic!("{name} is not offered"))
}

/// Points 3 and 4: MCP, workspace and write tools are offered with their own
/// text, a server without a definition here is named tool by tool, no server
/// starts, and nothing outside the removed sandbox changes.
#[tokio::test]
async fn the_model_sees_the_live_tools_of_the_real_home() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    own_slack(&home, tmp.path());
    seed(&home, &[("What is seven times eight?", "56")]);
    let (servers, spawns) = marked_servers(tmp.path(), SERVERS);
    let before = snapshot(tmp.path());
    let llm = model(None);
    let scored = replay(&home, &llm, &servers, 0, None)
        .await
        .expect("replay");

    let tools = offered(&llm);
    for name in [
        GMAIL_SEARCH,
        "mcp__gworkspace__manage_events",
        "mcp__trusty-search__search",
        "mcp__trusty-memory__memory_recall",
        SLACK_SEARCH,
        "send_email",
        "gmail_draft",
        "gmail_archive",
        "drive_create",
        "workspace_edit",
        "own_calendar",
        "own_tasks",
        "memory_remember",
        "save_markdown",
        "propose_handoff",
        "web_search",
        "okg_search",
        "about_me",
        "service_directory",
    ] {
        let tool = named(&tools, name);
        assert!(
            tool["description"].as_str().is_some_and(|d| d.len() > 10),
            "{tool}"
        );
        assert_eq!(tool["parameters"]["type"], "object", "{tool}");
    }
    let listed = trusty_gworkspace::tools::tool_list_response();
    let real = listed["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|t| t["name"] == "search_gmail_messages")
        .expect("the real definition");
    let shown = named(&tools, GMAIL_SEARCH);
    assert_eq!(
        shown["description"],
        format!(
            "[gworkspace] {}",
            real["description"].as_str().expect("text")
        )
    );
    // As live: one account is bound, so the model is offered no choice of it.
    let mut properties = real["inputSchema"]["properties"].clone();
    properties
        .as_object_mut()
        .expect("object")
        .remove("account");
    assert_eq!(shown["parameters"]["properties"], properties);
    let search = named(&tools, "mcp__trusty-search__search");
    assert!(
        search["parameters"]["properties"].get("project").is_none(),
        "{search}"
    );

    let unknown: Vec<String> = ["project_list", "session_list", "session_status"]
        .map(|tool| format!("mcp__trusty-mpm__{tool}"))
        .into();
    assert_eq!(scored.missing, unknown);
    assert!(scored.choice.is_none(), "no expectation, no verdict");
    assert_eq!(spawn_count(&spawns), 0, "a server started");
    assert_eq!(snapshot(tmp.path()), before, "a file changed");
}

/// Point 3: with no MCP server the list is, tool for tool and word for word,
/// the one a live ask of the same home sends.
#[tokio::test]
async fn the_native_tools_are_the_ones_a_live_ask_sends() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    seed(&home, &[("What is seven times eight?", "56")]);
    let servers = empty_servers(&tmp);
    let replayed = model(None);
    replay(&home, &replayed, &servers, 0, None)
        .await
        .expect("replay");

    let live = model(None);
    AskEngine::new(home.clone(), live.clone())
        .with_mcp_config(&servers)
        .with_account_binding(bound_to("synthetic"))
        .with_origin(Some(AskOrigin::Cli))
        .ask("What is seven times eight?")
        .await
        .expect("the live ask answers");
    assert_eq!(offered(&replayed), offered(&live));
}

/// Point 3: a turn with no known origin sees reads only, as a live one does.
#[tokio::test]
async fn a_read_only_origin_sees_no_write_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    TurnLog::for_home(&home)
        .append(&TurnRecord::now("What is seven times eight?", "56"))
        .expect("append");
    let (servers, _) = marked_servers(tmp.path(), SERVERS);
    let llm = model(None);
    let scored = replay(&home, &llm, &servers, 0, None)
        .await
        .expect("replay");
    let tools = offered(&llm);
    named(&tools, GMAIL_SEARCH);
    for write in ["send_email", "gmail_draft", "own_tasks", "memory_remember"] {
        assert!(!tools.iter().any(|t| t["name"] == write), "{write} offered");
    }
    // The shared file alone gives no home the slack server.
    assert!(!tools.iter().any(|t| t["name"] == SLACK_SEARCH));
    assert!(scored.missing.iter().any(|t| t == SESSIONS));
}

/// Point 3: the home's own `[mcp]` table takes a shared server away and adds
/// one, whose tools are named; neither is started.
#[tokio::test]
async fn the_homes_own_mcp_table_shapes_the_list() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    let (servers, spawns) = marked_servers(tmp.path(), SERVERS);
    configure(
        &home,
        &format!(
            "[mcp]\ndisabled = [\"gworkspace\"]\n[[mcp.servers]]\nname = \"trusty-things\"\n\
             [mcp.servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
            tmp.path().join("gworkspace.sh").display().to_string()
        ),
    );
    seed(&home, &[("What is seven times eight?", "56")]);
    let before = snapshot(tmp.path());
    let llm = model(None);
    let scored = replay(&home, &llm, &servers, 0, None)
        .await
        .expect("replay");
    let tools = offered(&llm);
    assert!(!tools.iter().any(|t| t["name"] == GMAIL_SEARCH));
    named(&tools, "mcp__trusty-search__search");
    assert!(
        scored
            .missing
            .iter()
            .any(|t| t == "mcp__trusty-things__rooms_list"),
        "{:?}",
        scored.missing
    );
    assert_eq!(spawn_count(&spawns), 0, "a server started");
    assert_eq!(snapshot(tmp.path()), before, "a file changed");
}

/// Point 3: a table that does not parse is an error without its text, never
/// a short list.
#[tokio::test]
async fn a_broken_mcp_table_stops_the_replay() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    configure(&home, "[mcp]\ndisabled = \"SYNTHETIC-VALUE\"\n");
    seed(&home, &[("What is seven times eight?", "56")]);
    let servers = empty_servers(&tmp);
    let llm = model(None);
    let error = replay(&home, &llm, &servers, 0, None)
        .await
        .expect_err("refused");
    assert!(matches!(error, ReplayError::ToolList(_)), "{error:?}");
    assert!(!format!("{error} {error:?}").contains("SYNTHETIC-VALUE"));
    assert!(llm.requests().is_empty(), "the model was asked");
}

/// Point 3: a server file that does not parse stops the replay in every tier,
/// with and without a table of the home's own; a live ask would only log it.
#[tokio::test]
async fn a_broken_server_file_stops_the_replay() {
    let broken = "{ SYNTHETIC-VALUE";
    for (tier, own_table) in [
        ("shared", false),
        ("shared", true),
        (".mcp.json", false),
        (".trusty-code/mcp.toml", false),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = full_home(&tmp);
        seed(&home, &[("What is seven times eight?", "56")]);
        if own_table {
            own_slack(&home, tmp.path());
        }
        let (servers, _) = marked_servers(tmp.path(), &["gworkspace"]);
        replay(&home, &model(None), &servers, 0, None)
            .await
            .expect("the whole files are fine");
        // The home is the project root of a home that names none.
        let path = match tier {
            "shared" => servers.clone(),
            file => home.path().join(file),
        };
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(&path, broken).expect("write");
        let before = snapshot(tmp.path());
        let llm = model(None);
        let error = replay(&home, &llm, &servers, 0, None)
            .await
            .expect_err(tier);
        assert!(
            matches!(error, ReplayError::ToolList(_)),
            "{tier}: {error:?}"
        );
        assert!(!format!("{error} {error:?}").contains("SYNTHETIC-VALUE"));
        assert!(llm.requests().is_empty(), "{tier}: the model was asked");
        assert_eq!(snapshot(tmp.path()), before, "{tier}: a file changed");
    }
}

/// Point 3: a server with a definition here shows its tools and misses none;
/// one without shows none and is named.
#[tokio::test]
async fn a_server_without_a_definition_is_named() {
    for (server, shown) in [
        ("gworkspace", Some(GMAIL_SEARCH)),
        ("trusty-search", Some("mcp__trusty-search__search")),
        ("trusty-memory", Some("mcp__trusty-memory__memory_recall")),
        ("slack-mcp", Some(SLACK_SEARCH)),
        ("trusty-mpm", None),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = full_home(&tmp);
        if server == "slack-mcp" {
            own_slack(&home, tmp.path());
        }
        seed(&home, &[("What is seven times eight?", "56")]);
        let (servers, _) = marked_servers(tmp.path(), &[server]);
        let llm = model(None);
        let scored = replay(&home, &llm, &servers, 0, None)
            .await
            .expect("replay");
        let tools = offered(&llm);
        match shown {
            Some(tool) => {
                named(&tools, tool);
                assert!(scored.missing.is_empty(), "{server}: {:?}", scored.missing);
            }
            None => {
                assert!(
                    !tools
                        .iter()
                        .any(|t| t["name"].as_str().is_some_and(|n| n.starts_with("mcp__")))
                );
                assert!(scored.missing.iter().any(|t| t == SESSIONS));
            }
        }
    }
}

/// Point 1: an empty list of allowed tools is an error, never "right".
#[tokio::test]
async fn an_empty_list_of_allowed_tools_is_an_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    seed(&home, &[("What is seven times eight?", "56")]);
    let servers = empty_servers(&tmp);
    let llm = model(None);
    let result = replay(&home, &llm, &servers, 0, expects(json!([]))).await;
    assert!(
        matches!(result, Err(ReplayError::NoExpectedTool)),
        "{result:?}"
    );
    assert!(llm.requests().is_empty(), "the model was asked");
}

/// Point 4: a native, a write and an MCP tool answer the refusal and nothing
/// else, so a mock swapped for its real tool fails here; a name off the list
/// reaches no tool at all.
#[tokio::test]
async fn every_offered_tool_is_refused_and_an_unknown_name_too() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    seed(&home, &[("What is seven times eight?", "56")]);
    let (servers, spawns) = marked_servers(tmp.path(), SERVERS);
    let before = snapshot(tmp.path());
    // Harmless when real: local reads and a file in the sandbox.
    for (name, args) in [
        ("save_markdown", json!({"content": "# Sample\n\nText."})),
        ("about_me", json!({})),
        ("gmail_draft", json!({"to": "reader@example.com"})),
        (GMAIL_SEARCH, json!({"query": "sample"})),
    ] {
        let llm = model(Some((name, args.clone())));
        let scored = replay(&home, &llm, &servers, 0, None)
            .await
            .expect("replay");
        let made: Vec<_> = scored
            .proposed
            .calls
            .iter()
            .map(|c| (c.name.as_str(), &c.args))
            .collect();
        assert_eq!(made, [(name, &args)]);
        let answered = format!("{:?}", llm.requests()[1]);
        assert!(answered.contains(REFUSED_IN_REPLAY), "{name}: {answered}");
    }

    let llm = model(Some(("no_such_tool", json!({}))));
    let scored = replay(&home, &llm, &servers, 0, Some(ToolExpectation::NoTool))
        .await
        .expect("replay");
    assert!(scored.proposed.calls.is_empty(), "{:?}", scored.proposed);
    let answered = format!("{:?}", llm.requests()[1]);
    assert!(
        answered.contains("no schema registered for tool 'no_such_tool'"),
        "{answered}"
    );
    let choice = scored.choice.expect("a verdict");
    assert_eq!(choice.verdict, ToolVerdict::NeedlessCall);
    assert_eq!(choice.first.as_deref(), Some("no_such_tool"));

    assert_eq!(spawn_count(&spawns), 0, "a server started");
    assert_eq!(snapshot(tmp.path()), before, "a file changed");
}

/// Points 1 and 2: each first call gets its verdict beside the word score,
/// which is the same with and without an expectation.
#[tokio::test]
async fn each_first_call_gets_its_verdict() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    seed(
        &home,
        &[("Look up the sample museum.", "A synthetic museum.")],
    );
    let (servers, _) = marked_servers(tmp.path(), SERVERS);
    let web =
        json!([{ "name": "web_search", "args": [{ "arg": "query", "holds": "Museum sample" }] }]);
    let either = json!([{ "name": "okg_search" }, { "name": "web_search" }]);
    let present = json!([{ "name": "web_search", "args": [{ "arg": "query", "holds": "" }] }]);
    let sessions = json!([{ "name": SESSIONS }]);
    let good = json!({ "query": "the sample museum hours" });
    let call = |name, args: &Value| Some((name, args.clone()));
    let none = Some(ToolExpectation::NoTool);
    use ToolVerdict::*;
    for (expect, made, verdict) in [
        (expects(web.clone()), call("web_search", &good), Right),
        (expects(either.clone()), call("web_search", &good), Right),
        (none.clone(), None, Right),
        (
            expects(web.clone()),
            call("web_search", &json!({ "query": "museum" })),
            WrongArgument,
        ),
        (
            expects(web.clone()),
            call("web_search", &json!({ "q": "sample museum" })),
            WrongArgument,
        ),
        (
            expects(present.clone()),
            call("web_search", &json!({})),
            WrongArgument,
        ),
        (expects(present), call("web_search", &good), Right),
        (expects(web.clone()), call("okg_search", &good), WrongTool),
        (expects(web.clone()), call("no_such_tool", &good), WrongTool),
        (expects(web), None, MissedCall),
        (none, call("web_search", &good), NeedlessCall),
        (expects(sessions), call("web_search", &good), NotOffered),
    ] {
        let first = made.as_ref().map(|(name, _)| name.to_string());
        let plain = replay(&home, &model(made.clone()), &servers, 0, None)
            .await
            .expect("replay");
        let judged = replay(&home, &model(made), &servers, 0, expect.clone())
            .await
            .expect("replay");
        assert_eq!(
            judged.choice,
            Some(ToolChoice { verdict, first }),
            "{expect:?}"
        );
        assert!(plain.choice.is_none());
        assert!(plain.score > 0.0, "the score is not zero for a reason");
        assert_eq!(judged.score, plain.score, "a verdict changed the score");
    }
}

/// Point 1: a tool the engine reads by itself is not the model's choice.
#[tokio::test]
async fn the_engines_own_read_is_no_choice_of_the_model() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    seed(&home, &[("Show my tasks", "None are open.")]);
    let (servers, _) = marked_servers(tmp.path(), SERVERS);
    let llm = model(None);
    let expect = expects(json!([{ "name": "mcp__gworkspace__list_tasks" }]));
    let scored = replay(&home, &llm, &servers, 0, expect)
        .await
        .expect("replay");
    assert_eq!(
        scored.choice,
        Some(ToolChoice {
            verdict: ToolVerdict::NoChoice,
            first: None
        })
    );
    assert_eq!(scored.proposed.calls.len(), 1, "{:?}", scored.proposed);
}

/// Point 6: counts per model and verdict; no text of a case in any form.
#[test]
fn the_summary_counts_and_holds_no_text_of_a_case() {
    let scored = |verdict: Option<ToolVerdict>| ReplayVerdict::Scored {
        proposed: ProposedActions {
            question: "CASE-TEXT question".into(),
            answer: Some("CASE-TEXT answer".into()),
            failure: Some("CASE-TEXT failure".into()),
            calls: Vec::new(),
        },
        recorded_answer: "CASE-TEXT recorded".into(),
        score: 0.5,
        // A model can write anything as a tool name.
        choice: verdict.map(|verdict| ToolChoice {
            verdict,
            first: Some("CASE-TEXT name".into()),
        }),
        missing: vec![SESSIONS.into()],
    };
    let mut summary = ReplaySummary::default();
    summary.add("small", &scored(Some(ToolVerdict::Right)));
    summary.add("small", &scored(Some(ToolVerdict::Right)));
    summary.add("small", &scored(Some(ToolVerdict::MissedCall)));
    summary.add("large", &scored(None));
    summary.add(
        "large",
        &ReplayVerdict::ContextUnavailable { needs: Vec::new() },
    );
    assert_eq!(
        summary.to_string(),
        format!(
            "large: no_expectation=1 context_unavailable=1 tools_not_shown={SESSIONS}\n\
             small: right=2 missed_call=1 no_expectation=0 context_unavailable=0 \
             tools_not_shown={SESSIONS}\n"
        )
    );
    assert!(!format!("{summary:?}").contains("CASE-TEXT"));
}

/// One synthetic case of `replay_tool_cases.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetCase {
    area: String,
    question: String,
    expect: ToolExpectation,
    /// A call that is right; `None` is an answer without a tool.
    right: Option<Call>,
    /// A call that gets `verdict`.
    wrong: Option<Call>,
    verdict: String,
}

#[derive(Deserialize)]
struct Call {
    name: String,
    args: Value,
}

/// Point 7: the case set covers every area, each expected tool and checked
/// argument is in the offered schema, and each case tells a right model from
/// a wrong one.
#[tokio::test]
async fn the_case_set_tells_a_right_choice_from_a_wrong_one() {
    let set: Vec<SetCase> =
        serde_json::from_str(include_str!("replay_tool_cases.json")).expect("the case set");
    assert_eq!(set.len(), 20);
    for area in [
        "search",
        "memory",
        "calendar",
        "mail",
        "workspace",
        "no_tool",
        "tempting",
    ] {
        assert!(set.iter().any(|c| c.area == area), "no case for {area}");
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = full_home(&tmp);
    let turns: Vec<(&str, &str)> = set
        .iter()
        .map(|c| (c.question.as_str(), "A synthetic answer."))
        .collect();
    seed(&home, &turns);
    let (servers, spawns) = marked_servers(tmp.path(), SERVERS);
    let mut summary = ReplaySummary::default();
    for (index, case) in set.iter().enumerate() {
        for (call, verdict) in [(&case.right, "right"), (&case.wrong, case.verdict.as_str())] {
            let call = call.as_ref().map(|c| (c.name.as_str(), c.args.clone()));
            let first = call.as_ref().map(|(name, _)| name.to_string());
            let llm = model(call);
            let expect = Some(case.expect.clone());
            let scored = replay(&home, &llm, &servers, index, expect)
                .await
                .expect("replay");
            let choice = scored.choice.clone().expect("a verdict");
            assert_eq!(choice.verdict.as_str(), verdict, "{}", case.question);
            assert_eq!(choice.first, first, "{}", case.question);
            if let ToolExpectation::AnyOf(tools) = &case.expect {
                let shown = offered(&llm);
                for tool in tools {
                    let schema = named(&shown, &tool.name);
                    for check in &tool.args {
                        assert!(
                            schema["parameters"]["properties"].get(&check.arg).is_some(),
                            "{} has no argument {}",
                            tool.name,
                            check.arg
                        );
                    }
                }
            }
            summary.add(
                "scripted",
                &ReplayVerdict::Scored {
                    proposed: scored.proposed,
                    recorded_answer: String::new(),
                    score: scored.score,
                    choice: scored.choice,
                    missing: scored.missing,
                },
            );
        }
    }
    let counts = &summary.models["scripted"].verdicts;
    assert_eq!(counts[&ToolVerdict::Right], 20);
    assert_eq!(counts.values().sum::<usize>(), 40);
    assert_eq!(spawn_count(&spawns), 0, "a server started");
}
