//! Event and unknown-origin turns run with a read-only registry (#12453 M24).
//!
//! Why: an event turn carries untrusted input (arriving mail) and an unknown
//! origin is not trusted either, so neither may reach a write, a send or a
//! proposal, whatever the instance's `[grants]` say. `Cli`, `Mcp`, `Plan` and
//! a turn with no origin keep the registry they had before this change. No
//! MCP server runs and no account is bound; the registry is built over an
//! empty tool set.
//! Test: this module IS the test surface.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{instance, tool_names, unbound};
use crate::ask::about_me::{AboutTurn, is_read_class};
use crate::ask::calendar::CALENDAR_TOOL_NAME;
use crate::ask::conflicts::CONFLICTS_TOOL_NAME;
use crate::ask::service_directory::SERVICE_DIRECTORY_TOOL_NAME;
use crate::ask::tasks::TASKS_TOOL_NAME;
use crate::ask::tools::{ToolScope, build_registry_bound, reads_only, scope_for};
use crate::ask::{
    ABOUT_ME_TOOL_NAME, AskOrigin, OKG_SEARCH_TOOL_NAME, PROPOSE_HANDOFF_TOOL_NAME,
    SAVE_MARKDOWN_TOOL_NAME, SEND_EMAIL_TOOL_NAME, WEB_SEARCH_TOOL_NAME,
};
use crate::assistants::AssistantHome;

/// The tools a full registry holds with no `[grants]` row.
const UNGRANTED: &[&str] = &[
    ABOUT_ME_TOOL_NAME,
    CONFLICTS_TOOL_NAME,
    OKG_SEARCH_TOOL_NAME,
    PROPOSE_HANDOFF_TOOL_NAME,
    SAVE_MARKDOWN_TOOL_NAME,
    SEND_EMAIL_TOOL_NAME,
    SERVICE_DIRECTORY_TOOL_NAME,
    WEB_SEARCH_TOOL_NAME,
];

/// The two own-write tools a `[grants]` row adds.
const GRANTED_EXTRA: &[&str] = &[CALENDAR_TOOL_NAME, TASKS_TOOL_NAME];

/// The tools an event or unknown-origin turn must never hold.
const NEVER_ON_EVENT: &[&str] = &[
    CALENDAR_TOOL_NAME,
    TASKS_TOOL_NAME,
    SAVE_MARKDOWN_TOOL_NAME,
    SEND_EMAIL_TOOL_NAME,
    PROPOSE_HANDOFF_TOOL_NAME,
];

/// The read tools a granted `Cli` registry holds over an empty tool set.
const READS: &[&str] = &[
    ABOUT_ME_TOOL_NAME,
    CONFLICTS_TOOL_NAME,
    OKG_SEARCH_TOOL_NAME,
    SERVICE_DIRECTORY_TOOL_NAME,
    WEB_SEARCH_TOOL_NAME,
];

/// `names`, owned and sorted.
fn sorted(names: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    out.sort();
    out
}

/// Grant both own-write tools in `home`'s seeded `config.toml`.
fn grant_all(home: &AssistantHome) {
    let path = home.config_path();
    let seeded = std::fs::read_to_string(&path).expect("seeded config.toml");
    let rows = "[grants]\nown_tasks = \"free\"\nown_calendar = \"free\"";
    std::fs::write(&path, format!("{seeded}\n{rows}\n")).expect("write config.toml");
}

/// The production registry for a turn from `origin`, granted or not, with
/// the temp root it lives under (keep it alive while calling a tool).
fn built_for(origin: Option<AskOrigin>, granted: bool) -> (tempfile::TempDir, ToolRegistry) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    if granted {
        grant_all(&home);
    }
    let turn = AboutTurn {
        origin,
        ..AboutTurn::default()
    };
    let registry = build_registry_bound(
        &home,
        &McpToolSet::default(),
        unbound(),
        turn,
        "ta-ask:test",
    )
    .registry;
    (tmp, registry)
}

/// The sorted tool names of the production registry for `origin`.
fn names_for(origin: Option<AskOrigin>, granted: bool) -> Vec<String> {
    tool_names(&built_for(origin, granted).1)
}

/// Assert the read-only set for `origin`: no write, send or propose tool by
/// name, every granted `Cli` read present, a dropped tool unknown to the
/// registry, and `about_me` listing only what is registered.
async fn assert_read_only(origin: AskOrigin) {
    let (_tmp, registry) = built_for(Some(origin), true);
    let names = tool_names(&registry);
    for tool in NEVER_ON_EVENT {
        assert!(!names.iter().any(|n| n == tool), "{origin:?}: {names:?}");
    }
    let cli = names_for(Some(AskOrigin::Cli), true);
    for tool in READS {
        assert!(cli.iter().any(|n| n == tool), "cli lacks {tool}: {cli:?}");
        assert!(names.iter().any(|n| n == tool), "{origin:?}: {names:?}");
    }
    assert_eq!(names, sorted(READS), "{origin:?}");

    // Absent, not present-and-refusing: the registry's own unknown-tool answer.
    let call = registry.dispatch(CALENDAR_TOOL_NAME, json!({})).await;
    assert!(call.is_error(), "{origin:?}: {}", call.content());
    assert!(
        call.content().contains("no tool registered"),
        "{origin:?}: {}",
        call.content()
    );

    // `about_me` is built from the registry, so it lists only what stays.
    let about = registry.dispatch(ABOUT_ME_TOOL_NAME, json!({})).await;
    assert!(!about.is_error(), "{}", about.content());
    let out: Value = serde_json::from_str(about.content()).expect("about_me json");
    assert_eq!(out["tools"]["count"], names.len(), "{out}");
    let listed = out["tools"].to_string();
    for tool in NEVER_ON_EVENT {
        assert!(!listed.contains(tool), "{origin:?} lists {tool}: {out}");
    }
}

/// Assert `origin` keeps the full registry: [`UNGRANTED`] with no grant, and
/// [`UNGRANTED`] plus [`GRANTED_EXTRA`] with both granted.
fn assert_unchanged(origin: Option<AskOrigin>) {
    assert_eq!(
        names_for(origin, false),
        sorted(UNGRANTED),
        "{origin:?} ungranted"
    );
    let granted: Vec<&str> = UNGRANTED.iter().chain(GRANTED_EXTRA).copied().collect();
    assert_eq!(
        names_for(origin, true),
        sorted(&granted),
        "{origin:?} granted"
    );
}

/// An event turn holds only reads, even with every write grant on.
#[tokio::test]
async fn an_event_turn_registers_no_write_tool_even_when_granted() {
    assert_eq!(scope_for(Some(AskOrigin::Event)), ToolScope::ReadOnly);
    assert_read_only(AskOrigin::Event).await;
}

/// An origin this build does not know gets the same read-only set.
#[tokio::test]
async fn an_unknown_origin_gets_the_read_only_set() {
    assert_eq!(scope_for(Some(AskOrigin::Unknown)), ToolScope::ReadOnly);
    assert_read_only(AskOrigin::Unknown).await;
}

/// A `Cli` turn keeps the registry it had before #12453 M24.
#[tokio::test]
async fn a_cli_turn_registry_is_unchanged() {
    assert_unchanged(Some(AskOrigin::Cli));
}

/// An `Mcp` turn keeps the registry it had before #12453 M24.
#[tokio::test]
async fn an_mcp_turn_registry_is_unchanged() {
    assert_unchanged(Some(AskOrigin::Mcp));
}

/// A `Plan` turn keeps the registry it had before #12453 M24.
#[tokio::test]
async fn a_plan_turn_registry_is_unchanged() {
    assert_unchanged(Some(AskOrigin::Plan));
}

/// A turn with no origin keeps today's full registry, grants included.
/// Known limit, closed by #12975 PR 2; that PR changes this test on purpose.
#[tokio::test]
async fn a_turn_with_no_origin_keeps_todays_registry() {
    assert_eq!(scope_for(None), ToolScope::Full);
    assert_unchanged(None);
}

/// A stand-in tool; only its name matters.
struct Named(&'static str);

#[async_trait]
impl ToolExecutor for Named {
    fn name(&self) -> &str {
        self.0
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.0, "parameters": {} } })
    }
    async fn execute(&self, _args: Value) -> ToolResult {
        ToolResult::ok("")
    }
}

/// The read-only set is derived from the tool class: over any registry it
/// keeps exactly the names `is_read_class` passes, and the production event
/// registry is every `Cli` read and nothing else.
#[tokio::test]
async fn the_read_only_set_is_derived_from_the_tool_class() {
    let mut mixed = ToolRegistry::new();
    let extra = ["mcp__trusty-search__search", "a_later_read_tool"];
    for name in NEVER_ON_EVENT.iter().chain(READS).chain(&extra) {
        mixed.register(Arc::new(Named(*name)));
    }
    let all = tool_names(&mixed);
    let expected: Vec<String> = all.iter().filter(|n| is_read_class(n)).cloned().collect();
    assert_eq!(tool_names(&reads_only(&mixed)), expected);
    for tool in NEVER_ON_EVENT {
        assert!(!is_read_class(tool), "{tool} is classed a read");
    }

    let event = names_for(Some(AskOrigin::Event), true);
    for name in &event {
        assert!(is_read_class(name), "{name} is not a read");
    }
    let cli = names_for(Some(AskOrigin::Cli), true);
    let cli_reads: Vec<String> = cli.into_iter().filter(|n| is_read_class(n)).collect();
    assert_eq!(event, cli_reads);
}
