//! The read-only `about_me` tool and the display-only client surface
//! (#12945, ruling Dd3).
//!
//! Why: the tool must list exactly the registry the gate built, must never
//! print a secret, a path or another instance, and the client surface must
//! change no gate decision and no tool list.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{Scripted, empty_servers, instance, text, tool_call, tool_names};
use crate::ask::about_me::{AboutMe, AboutTurn, ClientSurface, MAX_ABOUT_ME_BYTES};
use crate::ask::approval::{ApprovalCtx, AskTurn, permission, propose};
use crate::ask::mail::SEND_MAIL_KIND;
use crate::ask::owner_turns::test_support::{engine_turn, log_owner_turn};
use crate::ask::tools::build_registry;
use crate::ask::{ABOUT_ME_TOOL_NAME, AskEngine, AskOrigin, PROPOSE_HANDOFF_TOOL_NAME};
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::handoff::approvals::Approvals;
use crate::handoff::architect::ask_thread_id;

/// Every surface a client can report, the unknown one included.
const SURFACES: [ClientSurface; 8] = [
    ClientSurface::Macos,
    ClientSurface::Iphone,
    ClientSurface::Ipad,
    ClientSurface::Ios,
    ClientSurface::Tauri,
    ClientSurface::Web,
    ClientSurface::Tui,
    ClientSurface::Unknown,
];

/// Every origin a request can carry, none included.
const ORIGINS: [Option<AskOrigin>; 9] = [
    None,
    Some(AskOrigin::Cli),
    Some(AskOrigin::Mcp),
    Some(AskOrigin::Plan),
    Some(AskOrigin::Event),
    Some(AskOrigin::Chat),
    Some(AskOrigin::HandoffFinished),
    Some(AskOrigin::Check),
    Some(AskOrigin::Unknown),
];

/// A stand-in tool; only its name matters.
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

/// `about_me` for `home` over `registry`, with `turn` and no environment.
fn about(home: &AssistantHome, turn: AboutTurn, registry: &ToolRegistry) -> AboutMe {
    AboutMe::new(home, turn, registry, Some("izzie".into()), |_| None)
}

/// The tool's JSON reply to `args`; panics on a refusal.
async fn reply(tool: &AboutMe, args: Value) -> Value {
    let result = tool.execute(args).await;
    assert!(!result.is_error(), "{}", result.content());
    serde_json::from_str(result.content()).expect("about_me replies with JSON")
}

/// Every tool name under `tools.by_class`, sorted.
fn listed(out: &Value) -> Vec<String> {
    let mut names: Vec<String> = out["tools"]["by_class"]
        .as_object()
        .expect("by_class")
        .values()
        .flat_map(|names| names.as_array().cloned().unwrap_or_default())
        .filter_map(|name| name.as_str().map(str::to_string))
        .collect();
    names.sort();
    names
}

/// Every string anywhere in `value`.
fn strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| strings(v, out)),
        _ => {}
    }
}

/// Criterion 1: `about_me` is in the registry the gate returns, classed
/// read, and the list it prints equals that registry.
#[tokio::test]
async fn about_me_is_registered_and_lists_the_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let set = McpToolSet::load_at(&empty_servers(&tmp), home.path()).await;
    // #12975: an owner turn, which holds `propose_handoff`; no origin reads only.
    let registry = build_registry(&home, &set, AskOrigin::Cli, "ta-ask:test").registry;
    let names = tool_names(&registry);
    assert!(names.contains(&ABOUT_ME_TOOL_NAME.to_string()), "{names:?}");

    let result = registry.dispatch(ABOUT_ME_TOOL_NAME, json!({})).await;
    let out: Value = serde_json::from_str(result.content()).expect("json");
    assert_eq!(listed(&out), names);
    assert_eq!(out["tools"]["count"], names.len());
    let read = out["tools"]["by_class"]["read"].to_string();
    assert!(read.contains(ABOUT_ME_TOOL_NAME), "{out}");
    let proposes = out["tools"]["by_class"]["proposes"].to_string();
    assert!(proposes.contains(PROPOSE_HANDOFF_TOOL_NAME), "{out}");
}

/// Criterion 2, through the engine: the model, provider, limits, palace and
/// turn are this ask's.
#[tokio::test]
async fn about_me_reports_the_asks_model_and_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    std::fs::write(
        home.config_path(),
        "[ask]\nmodel = \"bedrock/us.anthropic.claude-opus-5-5\"\nmax_turns = 40\n",
    )
    .unwrap();
    let llm = Arc::new(Scripted::new(vec![
        tool_call(ABOUT_ME_TOOL_NAME, json!({})),
        text("here it is"),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_thread_key(Some("win-1".into()))
        .with_origin(Some(AskOrigin::Mcp))
        .with_client_surface(Some(ClientSurface::Ipad))
        .ask("hi")
        .await
        .unwrap();
    assert_eq!(answer, "here it is");
    let tool_reply = llm.requests()[1]
        .messages
        .iter()
        .find(|m| m.role == "tool")
        .and_then(|m| m.content.clone())
        .expect("tool reply");
    let out: Value = serde_json::from_str(&tool_reply).expect("json");
    assert_eq!(
        out["model"]["model"],
        "bedrock/us.anthropic.claude-opus-5-5"
    );
    assert_eq!(out["model"]["provider"], "bedrock");
    assert_eq!(out["limits"]["max_turns"], 40);
    assert_eq!(out["limits"]["rate_limit"], "none");
    // #12453 M47: the derived palace the memory tools use too.
    let own = crate::assistants::derived_palace("izzie");
    assert_eq!(out["palace"]["own"], own.as_str());
    assert!(out["build"]["version"].is_string(), "{out}");
    assert!(out["connectors"]["mcp_servers"].is_array(), "{out}");
    let turn = &out["turn"];
    assert_eq!(turn["assistant"], "izzie");
    assert_eq!(turn["origin"], "mcp");
    assert_eq!(turn["request_kind"], "ask");
    assert_eq!(turn["client_surface"], "ipad");
    assert_eq!(turn["client_surface_source"], "client_reported");
    let thread = turn["thread_id"].as_str().expect("thread id");
    assert!(thread.ends_with(":win-1"), "{thread}");
}

/// Criterion 4: a wire value outside the enum is `Unknown`, and the reply
/// prints `unknown`, never the caller's text.
#[tokio::test]
async fn an_unknown_surface_prints_unknown_not_the_callers_text() {
    const MARKER: &str = "foreign-client-MARKER-12945";
    let surface: ClientSurface = serde_json::from_value(json!(MARKER)).unwrap();
    assert_eq!(surface, ClientSurface::Unknown);
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let turn = AboutTurn {
        client_surface: Some(surface),
        ..AboutTurn::default()
    };
    let tool = about(&home, turn, &ToolRegistry::new());
    let out = reply(&tool, json!({})).await;
    assert_eq!(out["turn"]["client_surface"], "unknown");
    assert_eq!(out["turn"]["client_surface_source"], "unrecognized");
    assert!(!out.to_string().contains(MARKER), "{out}");
    for known in SURFACES {
        let wire = serde_json::to_value(known).unwrap();
        assert_eq!(wire, json!(known.as_str()));
    }
}

/// The origin is its own field: with no surface reported, the surface slot
/// reads `unknown` for every origin, never the origin's name.
#[tokio::test]
async fn origin_never_fills_the_client_surface_slot() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    for origin in ORIGINS {
        let turn = AboutTurn {
            origin,
            ..AboutTurn::default()
        };
        let out = reply(&about(&home, turn, &ToolRegistry::new()), json!({})).await;
        let turn = &out["turn"];
        assert_eq!(turn["client_surface"], "unknown", "{origin:?}: {out}");
        assert_eq!(turn["client_surface_source"], "absent", "{origin:?}: {out}");
        let expected = match origin {
            None => "none",
            Some(AskOrigin::Cli) => "cli",
            Some(AskOrigin::Mcp) => "mcp",
            Some(AskOrigin::Plan) => "plan",
            Some(AskOrigin::Event) => "event",
            Some(AskOrigin::Chat) => "chat",
            Some(AskOrigin::ChatOwner) => "chat_owner",
            Some(AskOrigin::HandoffFinished) => "handoff_finished",
            Some(AskOrigin::Check) => "check",
            Some(AskOrigin::Unknown) => "unknown",
        };
        assert_eq!(turn["origin"], expected, "{out}");
    }
}

/// What one plain ask decided: its answer, the gate's verdict on a pending
/// action, the tools offered to the model, and the owner-channel rule. The
/// action id is a random `wa-` id minted per run (`approval::propose`), so it
/// is replaced by [`ACTION_ID`] in the answer and the refusal; every other
/// byte of both is compared.
type Decision = (String, Result<(), String>, Vec<String>, bool);

/// Stands in for the per-run action id in a compared [`Decision`].
const ACTION_ID: &str = "wa-<per-run-id>";

/// One ask of "yes" over a home holding one pending send-mail action, sent
/// with `origin` and `surface`; the model tries the action as a write tool
/// does (the same shape as `daemon::tests::origin_tests::gate_for`).
async fn decide(origin: Option<AskOrigin>, surface: Option<ClientSurface>) -> Decision {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let ctx = ApprovalCtx {
        home: home.path().to_path_buf(),
        instance: home.id().as_str().to_string(),
        turn: engine_turn(&ask_thread_id(home.id()), Some("Email bob about lunch")),
        account: "ada@example.com".to_string(),
    };
    let payload = json!({"to": ["bob@example.com"], "subject": "Lunch", "body": "Noon?"});
    let id = propose(&ctx, SEND_MAIL_KIND, &payload)
        .expect("proposed")
        .id;
    log_owner_turn(home.path(), None, "Email bob about lunch", "Reply yes.");
    let hook_id = id.clone();
    let decided = Arc::new(Mutex::new(Vec::new()));
    let (hook_home, hook_decided) = (home.clone(), Arc::clone(&decided));
    let llm = Arc::new(Scripted::new(vec![text("done")]).on_call(move || {
        let ctx = ApprovalCtx {
            home: hook_home.path().to_path_buf(),
            instance: hook_home.id().as_str().to_string(),
            turn: AskTurn::current_or(ask_thread_id(hook_home.id())),
            account: "ada@example.com".to_string(),
        };
        // #12945: the refusal reason is kept; only the random id is masked.
        let result = permission(&ctx, SEND_MAIL_KIND, &hook_id, &payload)
            .map(drop)
            .map_err(|e| e.to_string().replace(hook_id.as_str(), ACTION_ID));
        hook_decided.lock().expect("lock").push(result);
    }));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(origin)
        .with_client_surface(surface)
        .ask("yes")
        .await
        .expect("the ask answers")
        .replace(id.as_str(), ACTION_ID);
    let gate = decided
        .lock()
        .expect("lock")
        .first()
        .cloned()
        .expect("gate ran");
    let mut offered: Vec<String> = llm.requests()[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect();
    offered.sort();
    (answer, gate, offered, AskOrigin::is_owner_channel(origin))
}

/// Trust (ruling Dd3): for every origin, each surface gives the same answer,
/// gate verdict, tool list and owner-channel rule as no surface.
#[tokio::test]
async fn a_surface_changes_no_gate_decision_or_tool_list() {
    for origin in ORIGINS {
        let baseline = decide(origin, None).await;
        for surface in SURFACES {
            let got = decide(origin, Some(surface)).await;
            assert_eq!(got, baseline, "{origin:?} with {surface:?}");
        }
    }
    // The check can fail: the owner's channel grants and the MCP one does not,
    // and the masked refusal still names its reason and the masked id.
    assert!(decide(Some(AskOrigin::Cli), None).await.1.is_ok());
    let refused = decide(Some(AskOrigin::Mcp), None).await.1;
    let reason = refused.expect_err("an MCP yes is refused");
    assert!(reason.contains("owner's channel"), "{reason}");
    assert!(reason.contains(ACTION_ID), "{reason}");
}

/// The surface reaches neither a `propose_handoff` reply nor the approvals
/// ledger nor the answer.
#[tokio::test]
async fn the_surface_never_reaches_a_proposal_or_its_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            PROPOSE_HANDOFF_TOOL_NAME,
            json!({ "task": "add a retry", "target": "architect", "key": "a-1" }),
        ),
        text("proposed"),
    ]));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_origin(Some(AskOrigin::Cli))
        .with_client_surface(Some(ClientSurface::Ipad))
        .ask("please get the fetcher fixed")
        .await
        .unwrap();
    let tool_reply = llm.requests()[1]
        .messages
        .iter()
        .find(|m| m.role == "tool")
        .and_then(|m| m.content.clone())
        .expect("tool reply");
    assert!(tool_reply.contains("pending_approval"), "{tool_reply}");
    let ledger = std::fs::read_to_string(Approvals::path_for(&home)).expect("ledger");
    for text in [&tool_reply, &ledger, &answer] {
        assert!(!text.contains("ipad"), "{text}");
        assert!(!text.contains("client_surface"), "{text}");
    }
}

/// Criterion 3: with every environment name set to a fake key, no secret
/// value, no absolute path and no other instance's id reaches the output.
#[tokio::test]
async fn no_secret_path_or_other_instance_reaches_the_output() {
    const SECRET: &str = "sk-FAKE-12945-do-not-print";
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let other = AssistantInstanceId::new("home-b").expect("valid id");
    AssistantHome::under(tmp.path().join("trusty-agents"), other)
        .ensure()
        .expect("ensure");
    std::fs::write(home.config_path(), "[memory]\nfan_out = [\"home-b\"]\n").unwrap();
    let set = McpToolSet::load_at(&empty_servers(&tmp), home.path()).await;
    let registry = build_registry(&home, &set, AskOrigin::Cli, "ta-ask:test").registry;
    let built = registry.dispatch(ABOUT_ME_TOOL_NAME, json!({})).await;
    // Process env is never set here (#12945): the fake key goes through the seam.
    let tool = AboutMe::new(&home, AboutTurn::default(), &registry, None, |_| {
        Some(SECRET.to_string())
    });
    let faked = reply(&tool, json!({})).await;
    assert_eq!(faked["model"]["mock_llm"], "set");
    let root = tmp.path().to_string_lossy().to_string();
    for out in [built.content().to_string(), faked.to_string()] {
        assert!(!out.contains(SECRET), "{out}");
        assert!(!out.contains("home-b"), "{out}");
        assert!(!out.contains(&root), "{out}");
        let value: Value = serde_json::from_str(&out).expect("json");
        let mut all = Vec::new();
        strings(&value, &mut all);
        for s in all {
            assert!(!s.starts_with('/') && !s.starts_with('~'), "a path: {s}");
        }
    }
}

/// Output stays under the cap with a long tool list, one section can be
/// asked for, and an unknown section or argument is refused.
#[tokio::test]
async fn the_reply_stays_under_the_cap_and_rejects_an_unknown_section() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let mut registry = ToolRegistry::new();
    for i in 0..300 {
        let name = format!("mcp__trusty-search__a_long_read_tool_name_{i:03}");
        registry.register(Arc::new(Named(name)));
    }
    let tool = about(&home, AboutTurn::default(), &registry);
    let full = tool.execute(json!({})).await;
    assert!(
        full.content().len() <= MAX_ABOUT_ME_BYTES,
        "{}",
        full.content().len()
    );
    let out: Value = serde_json::from_str(full.content()).expect("json");
    assert!(out["tools"]["truncated"].as_u64().unwrap_or(0) > 0, "{out}");
    assert_eq!(out["tools"]["count"], 301);

    let limits = reply(&tool, json!({ "section": "limits" })).await;
    let keys: Vec<String> = limits
        .as_object()
        .expect("object")
        .keys()
        .cloned()
        .collect();
    assert_eq!(keys, vec!["limits".to_string()]);
    for bad in [
        json!({ "section": "secrets" }),
        json!({ "section": 5 }),
        json!({ "instance": "home-b" }),
        json!("model"),
    ] {
        assert!(tool.execute(bad.clone()).await.is_error(), "{bad}");
    }
}

/// #12945 review: a reply still over the cap once every tool is cut (300
/// distinct connectors; then also a long multi-byte model string) stays
/// under the cap, says what was cut, and still parses.
#[tokio::test]
async fn a_reply_over_the_cap_after_every_tool_cut_is_still_capped_and_marked() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let mut registry = ToolRegistry::new();
    for i in 0..300 {
        let name = format!("mcp__connector-server-{i:03}__read");
        registry.register(Arc::new(Named(name)));
    }
    let long_model = format!("openrouter/{}", "\u{e9}x".repeat(3000));
    let cases = [
        (AboutTurn::default(), false),
        (
            AboutTurn {
                limits: crate::ask::AskLimits {
                    model: long_model.clone(),
                    ..AboutTurn::default().limits
                },
                ..AboutTurn::default()
            },
            true,
        ),
    ];
    for (turn, whole_reply_cut) in cases {
        let tool = about(&home, turn, &registry);
        for args in [json!({}), json!({ "section": "connectors" })] {
            let result = tool.execute(args.clone()).await;
            assert!(!result.is_error(), "{}", result.content());
            let text = result.content();
            assert!(text.len() <= MAX_ABOUT_ME_BYTES, "{args}: {}", text.len());
            let out: Value = serde_json::from_str(text).expect("the cut reply parses");
            let marked = if whole_reply_cut && args == json!({}) {
                out["truncated"]["reason"].is_string()
            } else {
                out["connectors"]["truncated"].as_u64().unwrap_or(0) > 0
            };
            assert!(marked, "{args}: no cut marker: {out}");
            assert!(!text.contains(&long_model), "{args}");
        }
    }
}

/// Criterion 7: the system prompt names the tool and holds no fact it reads.
#[test]
fn the_system_prompt_points_at_about_me() {
    let tmp = tempfile::tempdir().unwrap();
    let prompt = crate::ask::system_prompt(&instance(&tmp), "be brief");
    assert!(
        prompt.contains(
            "For your model, tools, limits or memory settings, call `about_me`; do not guess."
        ),
        "{prompt}"
    );
    assert!(!prompt.contains(crate::agents::FALLBACK_MODEL), "{prompt}");
}
