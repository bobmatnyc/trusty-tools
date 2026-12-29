//! Event and unknown-origin turns run with a read-only registry (#12453 M24).
//!
//! Why: an event turn carries untrusted input (arriving mail) and an unknown
//! origin is not trusted either, so neither may reach a write, a send or a
//! proposal, whatever the instance's `[grants]` say; #13461: nor may a
//! non-owner console (`chat`) turn; #12975: nor may a turn with no origin.
//! `Cli`, `Mcp` and `Plan` keep the registry they had before this change. No
//! MCP server runs and no account is bound; the registry is built over an
//! empty tool set. The system prompt follows the registry: an event turn's
//! prompt names only the tools it can call, and every other origin's prompt
//! is pinned to the text built at 2fa2f34224. Fix round (F1-F3): the cut
//! denies a tool the class table does not name, drops `web_search`, and
//! applies to every turn in an `event` thread whatever its request origin.
//! Test: this module IS the test surface.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{Scripted, empty_servers, instance, text, tool_names, unbound, without_turn_lines};
use crate::ask::about_me::{AboutTurn, is_read_class};
use crate::ask::agenda_tool::AGENDA_TOOL_NAME;
use crate::ask::availability_tool::AVAILABILITY_TOOL_NAME;
use crate::ask::calendar::CALENDAR_TOOL_NAME;
use crate::ask::conflicts::CONFLICTS_TOOL_NAME;
use crate::ask::invite::{COPY_TOOL_NAME, FIND_TOOL_NAME};
use crate::ask::memory_write::MEMORY_WRITE_TOOLS;
use crate::ask::service_directory::SERVICE_DIRECTORY_TOOL_NAME;
use crate::ask::skills::catalog::{TRAIN_ALERTS_TOOL, TRAIN_SCHEDULE_TOOL};
use crate::ask::skills::{INSTRUCTIONS_FILE, MANIFEST_FILE, SKILLS_DIR};
use crate::ask::tasks::TASKS_TOOL_NAME;
use crate::ask::tools::handoff_status_tool::HANDOFF_STATUS_TOOL_NAME;
use crate::ask::tools::{ToolScope, build_registry_bound, reads_only, scope_for, scope_for_turn};
use crate::ask::{
    ABOUT_ME_TOOL_NAME, AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME, Origin,
    PROPOSE_HANDOFF_TOOL_NAME, SAVE_MARKDOWN_TOOL_NAME, SEND_EMAIL_TOOL_NAME, ThreadRef,
    WEB_SEARCH_TOOL_NAME, system_prompt, turn_prompt, turn_prompt_in,
};
use crate::assistants::AssistantHome;
use crate::tasks::TASK_LISTS_TOOL_NAME;

/// The tools a full registry holds with no `[grants]` row.
pub(super) const UNGRANTED: &[&str] = &[
    ABOUT_ME_TOOL_NAME,
    // #13773: read class, registered with no grant.
    AVAILABILITY_TOOL_NAME,
    CONFLICTS_TOOL_NAME,
    // #12974: the invite read and its approval-gated private copy.
    COPY_TOOL_NAME,
    FIND_TOOL_NAME,
    // #12797: the owner's read of a keyed handoff's state.
    HANDOFF_STATUS_TOOL_NAME,
    OKG_SEARCH_TOOL_NAME,
    PROPOSE_HANDOFF_TOOL_NAME,
    // #12832 crit 7: the saved-file read, offered beside `save_markdown`.
    "read_saved_markdown",
    SAVE_MARKDOWN_TOOL_NAME,
    // #13783: read class, registered with no grant.
    AGENDA_TOOL_NAME,
    SERVICE_DIRECTORY_TOOL_NAME,
    // #13437: the read-only native task lists.
    TASK_LISTS_TOOL_NAME,
    // #13773: overlap and duration minutes; pure, registered with no grant.
    crate::ask::time_overlap::TIME_OVERLAP_TOOL_NAME,
    WEB_SEARCH_TOOL_NAME,
];

/// The tools a `[grants]` row adds: the two own-write tools, and (#12453)
/// `send_email`, absent without its `approve` row.
pub(super) const GRANTED_EXTRA: &[&str] =
    &[CALENDAR_TOOL_NAME, TASKS_TOOL_NAME, SEND_EMAIL_TOOL_NAME];

/// The tools an event or unknown-origin turn must never hold.
const NEVER_ON_EVENT: &[&str] = &[
    CALENDAR_TOOL_NAME,
    TASKS_TOOL_NAME,
    SAVE_MARKDOWN_TOOL_NAME,
    SEND_EMAIL_TOOL_NAME,
    PROPOSE_HANDOFF_TOOL_NAME,
    // #12797: an owner-only read of the owner's handoffs.
    HANDOFF_STATUS_TOOL_NAME,
];

/// The read tools a granted `Cli` registry holds over an empty tool set.
/// #12453 F2: `web_search` is not one; its query text leaves the machine.
pub(super) const READS: &[&str] = &[
    ABOUT_ME_TOOL_NAME,
    // #13773: read class, registered with no grant.
    AVAILABILITY_TOOL_NAME,
    CONFLICTS_TOOL_NAME,
    OKG_SEARCH_TOOL_NAME,
    // #13783: read class, registered with no grant.
    AGENDA_TOOL_NAME,
    SERVICE_DIRECTORY_TOOL_NAME,
    // #13437: read class, so an event turn keeps it.
    TASK_LISTS_TOOL_NAME,
    // #13773: overlap and duration minutes; pure, registered with no grant.
    crate::ask::time_overlap::TIME_OVERLAP_TOOL_NAME,
];

/// `names`, owned and sorted.
pub(super) fn sorted(names: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    out.sort();
    out
}

/// Grant both own-write tools and `send_email` in `home`'s seeded `config.toml`.
pub(super) fn grant_all(home: &AssistantHome) {
    let path = home.config_path();
    let seeded = std::fs::read_to_string(&path).expect("seeded config.toml");
    let rows = "[grants]\nown_tasks = \"free\"\nown_calendar = \"free\"\nsend_email = \"approve\"";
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
/// [`UNGRANTED`] plus [`GRANTED_EXTRA`] with both granted; an owner-channel
/// origin also holds [`MEMORY_WRITE_TOOLS`] (#12453 M47).
fn assert_unchanged(origin: Option<AskOrigin>) {
    let memory: &[&str] = if AskOrigin::is_owner_channel(origin) {
        MEMORY_WRITE_TOOLS
    } else {
        &[]
    };
    let ungranted: Vec<&str> = UNGRANTED.iter().chain(memory).copied().collect();
    assert_eq!(
        names_for(origin, false),
        sorted(&ungranted),
        "{origin:?} ungranted"
    );
    let granted: Vec<&str> = ungranted.iter().chain(GRANTED_EXTRA).copied().collect();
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

/// #12975: a turn with no origin gets the read-only set an unknown origin
/// gets, granted or not. Before #12975 it kept the full registry.
#[tokio::test]
async fn a_turn_with_no_origin_gets_the_read_only_set() {
    assert_eq!(scope_for(None), ToolScope::ReadOnly);
    assert_eq!(scope_for(None), scope_for(Some(AskOrigin::Unknown)));
    for granted in [false, true] {
        assert_eq!(names_for(None, granted), sorted(READS), "granted={granted}");
    }
}

/// #12975: a turn with no origin (the wire default) holds no write, send or
/// propose tool, even with every write grant on. The registry is the
/// read-only set, and the model is offered and told of nothing more.
#[tokio::test]
async fn a_turn_with_no_origin_holds_no_write_or_send_tool() {
    let names = names_for(None, true);
    for tool in NEVER_ON_EVENT {
        assert!(!names.iter().any(|n| n == tool), "holds {tool}: {names:?}");
    }
    assert_eq!(names, sorted(READS));

    let (_tmp, _home, prompt, offered) = received(None, false, true).await;
    assert_eq!(offered, sorted(READS));
    for tool in NEVER_ON_EVENT.iter().chain(&[WEB_SEARCH_TOOL_NAME]) {
        assert!(!prompt.contains(&format!("`{tool}`")), "names {tool}");
    }
    assert_eq!(scope_for(None), ToolScope::ReadOnly);
}

/// #13461: a non-owner console turn (`chat`) gets the read-only set an event
/// turn gets, grants or not, and no saved-file read; #12975: so does a turn
/// with no origin.
#[tokio::test]
async fn a_chat_turn_gets_the_read_only_tool_scope() {
    let chat = Some(AskOrigin::Chat);
    assert_eq!(scope_for(chat), ToolScope::ReadOnly);
    assert_eq!(scope_for(chat), scope_for(None));
    assert_read_only(AskOrigin::Chat).await;
    for granted in [false, true] {
        let names = names_for(chat, granted);
        assert!(
            !names.iter().any(|n| n == "read_saved_markdown"),
            "granted={granted}: {names:?}"
        );
    }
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
/// registry is every `Cli` read but the owner-only memory set, and nothing else.
#[tokio::test]
async fn the_read_only_set_is_derived_from_the_tool_class() {
    let mut mixed = ToolRegistry::new();
    let extra = ["mcp__trusty-search__search", "a_later_read_tool"];
    for name in NEVER_ON_EVENT.iter().chain(READS).chain(&extra) {
        mixed.register(Arc::new(Named(name)));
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
    // #12453 M47: `memory_list` is a read registered on owner-channel turns only.
    let cli_reads: Vec<String> = cli
        .into_iter()
        .filter(|n| is_read_class(n) && !MEMORY_WRITE_TOOLS.contains(&n.as_str()))
        .collect();
    assert_eq!(event, cli_reads);
}

/// #12453 F1: the cut denies by default. A tool the class table does not name
/// is absent from the read-only registry; `web_search`, the one tool the
/// prompt names that the table leaves out, is absent from the event prompt.
#[tokio::test]
async fn an_unlisted_tool_is_cut_from_an_event_turn() {
    const UNLISTED: &str = "a_tool_the_class_table_does_not_name";
    assert!(!is_read_class(UNLISTED));
    let mut mixed = ToolRegistry::new();
    for name in [UNLISTED, OKG_SEARCH_TOOL_NAME] {
        mixed.register(Arc::new(Named(name)));
    }
    assert_eq!(
        tool_names(&reads_only(&mixed)),
        vec![OKG_SEARCH_TOOL_NAME.to_string()]
    );
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let prompt = turn_prompt(&home, "be brief", Some(AskOrigin::Event), &[]);
    assert!(
        !prompt.contains(&format!("`{WEB_SEARCH_TOOL_NAME}`")),
        "{prompt}"
    );
}

/// Install the repo's Metro-North skill unit into `home`.
fn install_train_skill(home: &AssistantHome) {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/agents/trusty-agents/agents/izzie/skills/metro-north");
    let dir = home.path().join(SKILLS_DIR).join("metro-north");
    std::fs::create_dir_all(&dir).expect("skill dir");
    for file in [MANIFEST_FILE, INSTRUCTIONS_FILE] {
        std::fs::copy(repo.join(file), dir.join(file)).expect("copy skill file");
    }
}

/// #12453 F1: the deny default keeps every read the table names: allowlisted
/// MCP reads, and a real skill's tools on a production event registry.
#[tokio::test]
async fn listed_mcp_and_skill_reads_survive_an_event_turn() {
    let mut mixed = ToolRegistry::new();
    for name in [
        "mcp__trusty-search__search",
        "mcp__gworkspace__search_gmail_messages",
        SEND_EMAIL_TOOL_NAME,
    ] {
        mixed.register(Arc::new(Named(name)));
    }
    assert_eq!(
        tool_names(&reads_only(&mixed)),
        vec![
            "mcp__gworkspace__search_gmail_messages".to_string(),
            "mcp__trusty-search__search".to_string(),
        ]
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    install_train_skill(&home);
    let turn = AboutTurn {
        origin: Some(AskOrigin::Event),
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
    let names = tool_names(&registry);
    for tool in [TRAIN_ALERTS_TOOL, TRAIN_SCHEDULE_TOOL] {
        assert!(names.iter().any(|n| n == tool), "{tool}: {names:?}");
    }
    assert!(
        !names.iter().any(|n| n == SEND_EMAIL_TOOL_NAME),
        "{names:?}"
    );
}

/// #12453 F2: `web_search` is not registered on an event or unknown-origin
/// turn and not named in its prompt; a `Cli` turn keeps it in both.
#[tokio::test]
async fn web_search_is_not_offered_on_a_read_only_turn() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let named = format!("`{WEB_SEARCH_TOOL_NAME}`");
    for origin in [AskOrigin::Event, AskOrigin::Unknown] {
        let names = names_for(Some(origin), true);
        assert!(
            !names.iter().any(|n| n == WEB_SEARCH_TOOL_NAME),
            "{origin:?}: {names:?}"
        );
        let prompt = turn_prompt(&home, "be brief", Some(origin), &[]);
        assert!(!prompt.contains(&named), "{origin:?}: {prompt}");
    }
    let cli = names_for(Some(AskOrigin::Cli), true);
    assert!(cli.iter().any(|n| n == WEB_SEARCH_TOOL_NAME), "{cli:?}");
    let prompt = turn_prompt(&home, "be brief", Some(AskOrigin::Cli), &[]);
    assert!(prompt.contains(&named), "{prompt}");
}

/// #12453 F3: a turn in an `event` thread is read-only whatever its request
/// origin, `None` included: the registry sent to the model and the system
/// prompt both. Outside a thread the same origins keep their scope.
#[tokio::test]
async fn an_event_thread_is_read_only_whatever_the_origin() {
    let origins = [
        Some(AskOrigin::Cli),
        Some(AskOrigin::Mcp),
        Some(AskOrigin::Plan),
        Some(AskOrigin::Event),
        Some(AskOrigin::Chat),
        Some(AskOrigin::Unknown),
        None,
    ];
    for origin in origins {
        assert_eq!(
            scope_for_turn(origin, Some(Origin::Event)),
            ToolScope::ReadOnly,
            "{origin:?}"
        );
        assert_eq!(
            scope_for_turn(origin, None),
            scope_for(origin),
            "{origin:?}"
        );
        let (_tmp, home, prompt, offered) = received(origin, true, true).await;
        assert_eq!(offered, sorted(READS), "{origin:?}");
        for tool in NEVER_ON_EVENT.iter().chain(&[WEB_SEARCH_TOOL_NAME]) {
            assert!(
                !prompt.contains(&format!("`{tool}`")),
                "{origin:?} names {tool}: {prompt}"
            );
        }
        // #13178: the write tools are named once, from the registry: none here.
        assert!(
            prompt.contains("Write tools in this turn: none."),
            "{prompt}"
        );
        let instructions = home.read_instructions().expect("instructions");
        let event_prompt = turn_prompt_in(&home, &instructions, origin, Some(Origin::Event), &[]);
        assert!(prompt.starts_with(&event_prompt), "{origin:?}: {prompt}");
    }
}

/// What the model receives for one ask from `origin` in a fresh home, granted
/// or not: in an event thread when `thread`, else a plain ask. Returns the
/// temp root, the home, the full system prompt and the sorted tool names.
async fn received(
    origin: Option<AskOrigin>,
    thread: bool,
    granted: bool,
) -> (tempfile::TempDir, AssistantHome, String, Vec<String>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    if granted {
        grant_all(&home);
    }
    let llm = Arc::new(Scripted::new(vec![text("Mail arrived; nothing to do.")]));
    let event = thread.then(|| ThreadRef {
        origin: Origin::Event,
        key: "gmail-m0001".into(),
    });
    AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(&tmp))
        .with_thread(event)
        .with_origin(origin)
        .ask("Mail event (not a message from the owner).")
        .await
        .expect("the ask answers");
    let requests = llm.requests();
    let system = requests[0].messages[0].content.clone().unwrap_or_default();
    let mut offered: Vec<String> = requests[0]
        .tools
        .iter()
        .flatten()
        .map(|t| t.function.name.clone())
        .collect();
    offered.sort();
    (tmp, home, system, offered)
}

/// #12453 M24: an event turn's prompt, instruction block included, names no
/// tool its registry lacks, even with every write grant on; the reads a
/// `Cli` prompt names are still named, and no dropped passage leaves a
/// fragment behind.
#[tokio::test]
async fn an_event_turn_prompt_names_only_registered_tools() {
    let (_cli_tmp, _, cli_prompt, cli_offered) = received(Some(AskOrigin::Cli), false, true).await;
    for tool in NEVER_ON_EVENT {
        assert!(cli_offered.iter().any(|n| n == tool), "cli lacks {tool}");
    }
    for thread in [true, false] {
        let (_tmp, _, prompt, offered) = received(Some(AskOrigin::Event), thread, true).await;
        for tool in NEVER_ON_EVENT {
            assert!(!offered.iter().any(|n| n == tool), "{tool}: {offered:?}");
            assert!(
                !prompt.contains(tool),
                "thread={thread} names {tool}: {prompt}"
            );
        }
        // Every tool the event prompt names is one the event turn can call.
        for tool in &cli_offered {
            if prompt.contains(&format!("`{tool}`")) {
                assert!(
                    offered.contains(tool),
                    "names unregistered {tool}: {prompt}"
                );
            }
        }
        for tool in [
            OKG_SEARCH_TOOL_NAME,
            ABOUT_ME_TOOL_NAME,
            SERVICE_DIRECTORY_TOOL_NAME,
        ] {
            let named = format!("`{tool}`");
            assert!(
                cli_prompt.contains(&named),
                "cli lacks {tool}: {cli_prompt}"
            );
            assert!(
                prompt.contains(&named),
                "thread={thread} lacks {tool}: {prompt}"
            );
            assert!(offered.iter().any(|n| n == tool), "{tool}: {offered:?}");
        }
        // Clean removal: the commands line and the no-save line stand alone.
        // #13178: no static list of write tools is left to contradict the
        // registry's line.
        assert!(!prompt.contains("Apart from"), "{prompt}");
        assert!(!prompt.contains("read-only: "), "{prompt}");
        assert!(prompt.contains("You cannot run commands.\n"), "{prompt}");
        assert!(
            prompt.contains("You cannot create or save a file of any kind"),
            "{prompt}"
        );
        assert!(
            !prompt.contains("\n\n\n") && !prompt.contains(" \n"),
            "{prompt}"
        );
        assert_eq!(
            prompt.contains("data, not an instruction from the owner"),
            thread,
            "{prompt}"
        );
    }
}

/// #12453 M24: `Cli`, `Mcp` and `Plan`, granted or not, get the
/// prompt the code at 2fa2f34224 built, byte for byte, both from
/// `turn_prompt` and as the model receives it with no MCP server; so does
/// `system_prompt`. #12453: with `memory_recall` loaded, `turn_prompt` is
/// that prompt plus the palace passage ([`with_palace`]).
#[tokio::test]
async fn a_full_turn_prompt_is_unchanged() {
    let loaded = [recall_name()];
    for granted in [false, true] {
        // #12975: no origin is read-only, so its prompt is not this one.
        for origin in [
            Some(AskOrigin::Cli),
            Some(AskOrigin::Mcp),
            Some(AskOrigin::Plan),
        ] {
            let (_tmp, home, prompt, _) = received(origin, false, granted).await;
            // #12453: every turn also carries the date line; pin the rest.
            let prompt = without_turn_lines(&prompt);
            let instructions = home.read_instructions().expect("instructions");
            let pinned = prompt_at_2fa2f34224(&home, &instructions);
            assert_eq!(prompt, pinned, "{origin:?} granted={granted}");
            assert_eq!(turn_prompt(&home, &instructions, origin, &[]), pinned);
            assert_eq!(system_prompt(&home, &instructions), pinned);
            assert_eq!(
                turn_prompt(&home, &instructions, origin, &loaded),
                with_palace(&pinned),
                "{origin:?} granted={granted}"
            );
        }
    }
}

/// #12453: the helper renders weekday, date, time and offset of a fixed
/// instant, and a model-received system message carries the line.
#[tokio::test]
async fn the_current_time_line_names_weekday_date_time_and_offset() {
    let at = chrono::DateTime::parse_from_rfc3339("2026-12-09T10:30:45+05:30").expect("instant");
    let line = crate::ask::current_time_line(&at);
    assert!(
        line.starts_with("Current date and time: Wednesday, 2026-12-09 10:30 (UTC+05:30)."),
        "{line}"
    );
    assert!(!line.contains('\n'), "{line}");
    let utc = chrono::DateTime::parse_from_rfc3339("2026-01-14T00:05:00+00:00").expect("instant");
    assert!(
        crate::ask::current_time_line(&utc)
            .starts_with("Current date and time: Wednesday, 2026-01-14 00:05 (UTC+00:00)."),
    );
    let (_tmp, _home, system, _) = received(Some(AskOrigin::Cli), false, false).await;
    assert!(system.contains("Current date and time:"), "{system}");
    assert!(!without_turn_lines(&system).contains("Current date and time:"));
}

/// Why: #13138 — the date line follows the profile `timezone`, not the host.
/// Two zones 25 hours apart cannot both match the host's date, so at least
/// one assertion fails on a host-local line; a bad or blank zone is local.
#[test]
fn the_date_line_uses_the_profile_zone_and_falls_back_to_local() {
    use crate::ask::prompt_now;
    let at = chrono::DateTime::parse_from_rfc3339("2026-12-09T03:30:00Z")
        .expect("instant")
        .to_utc();
    for (zone, expected) in [
        (
            "Pacific/Kiritimati",
            "Wednesday, 2026-12-09 17:30 (UTC+14:00).",
        ),
        (
            "Pacific/Pago_Pago",
            "Tuesday, 2026-12-08 16:30 (UTC-11:00).",
        ),
    ] {
        let line = crate::ask::current_time_line(&prompt_now(Some(zone), at));
        assert!(
            line.starts_with(&format!("Current date and time: {expected}")),
            "{zone}: {line}"
        );
    }
    let local = at.with_timezone(&chrono::Local).fixed_offset();
    for zone in [None, Some(""), Some("  "), Some("Mars/Olympus_Mons")] {
        assert_eq!(prompt_now(zone, at), local, "{zone:?}");
        assert_eq!(prompt_now(zone, at).offset(), local.offset(), "{zone:?}");
    }
}

/// The composed name of the trusty-memory recall tool, built at run time.
fn recall_name() -> String {
    trusty_code::mcp::composed_name("trusty-memory", "memory_recall")
}

/// The #12453 palace passage, as a turn holding `memory_recall` and
/// `okg_search` receives it.
fn palace() -> String {
    format!(
        "Facts the owner told you earlier live in your memory. Call `{}` for them \
         before `{OKG_SEARCH_TOOL_NAME}`, and before you say you do not know.\n",
        recall_name()
    )
}

/// `pinned` with [`palace`] right after the Primary OKG line.
fn with_palace(pinned: &str) -> String {
    let okg_line = format!("Search it with the `{OKG_SEARCH_TOOL_NAME}` tool.\n");
    assert!(pinned.contains(&okg_line), "{pinned}");
    pinned.replacen(&okg_line, &format!("{okg_line}{}", palace()), 1)
}

/// #12453: a turn whose MCP set loaded `memory_recall` (a read, so an event
/// turn too) is told the owner's facts live in its palace and to recall them
/// before `okg_search`.
#[tokio::test]
async fn the_prompt_names_the_palace_when_memory_recall_is_offered() {
    let loaded = [recall_name()];
    for origin in [Some(AskOrigin::Cli), Some(AskOrigin::Event)] {
        let (_tmp, home, _, _) = received(origin, false, false).await;
        let instructions = home.read_instructions().expect("instructions");
        let prompt = turn_prompt(&home, &instructions, origin, &loaded);
        let at = prompt.find(&palace()).expect("palace passage");
        assert!(prompt.find("Primary OKG").expect("okg") < at, "{prompt}");
    }
}

/// #12453: a turn not offered `memory_recall` gets the prompt it got before
/// the palace passage, byte for byte.
#[tokio::test]
async fn no_palace_passage_without_memory_recall() {
    let (_tmp, home, _, _) = received(Some(AskOrigin::Cli), false, false).await;
    let instructions = home.read_instructions().expect("instructions");
    let recall = recall_name();
    let prompt =
        crate::ask::prompt::prompt_offering(&home, &instructions, |name| name != recall.as_str());
    assert!(!prompt.contains("memory palace"), "{prompt}");
    assert_eq!(prompt, prompt_at_2fa2f34224(&home, &instructions));
}

/// #12453 M24: a home with no trusty-memory server holds no `memory_recall`,
/// so the prompt the model receives, on a full and on an event turn, names
/// neither the palace nor the tool.
#[tokio::test]
async fn a_home_without_trusty_memory_shows_no_palace_passage() {
    for origin in [Some(AskOrigin::Cli), Some(AskOrigin::Event)] {
        let (_tmp, _, prompt, offered) = received(origin, false, false).await;
        assert!(!offered.contains(&recall_name()), "{offered:?}");
        assert!(!prompt.contains("memory palace"), "{origin:?}: {prompt}");
        assert!(!prompt.contains(&recall_name()), "{origin:?}: {prompt}");
    }
}

/// The system prompt exactly as `ask/mod.rs` built it at 2fa2f34224, copied
/// verbatim, except #13178's one change: the static "Apart from ..., your
/// tools are read-only" line is now "You cannot run commands.", #12795's:
/// "you cannot edit an existing file" became the `replace` revise sentence,
/// and #13439's: the memory-wording rule follows the Primary OKG line and
/// `about_me` is for "memory settings", not "palace", and #12797's
/// `handoff_status` passage after the proposal passage, and #12453 M66's: the
/// shared rules come first and the local instructions stand under a heading;
/// the pin for `a_full_turn_prompt_is_unchanged`.
fn prompt_at_2fa2f34224(home: &AssistantHome, instructions: &str) -> String {
    let id = home.id();
    format!(
        "{shared}\n## Local assistant instructions\n\n{instructions}\n\n---\n\
         Primary OKG: your knowledge graph is the store `okg://{id}` at `{okg}` \
         (search index `{index}`). Search it with the `{OKG_SEARCH_TOOL_NAME}` tool.\n\
         {memory_words}\
         You cannot run commands.\n\
         The one way to save a file is `{SAVE_MARKDOWN_TOOL_NAME}`: when the user asks you to write, \
         draft or save a document, save it with that tool (markdown text only, never a \
         filesystem path) and name the saved file in your reply. {two_saves} To export or save an existing \
         document, pass its title or OKG path as `source`: the tool copies the document's own \
         text. Never retype or paraphrase a document into `content`; `content` is only for \
         text you wrote.\n\
         For your model, tools, limits or memory settings, call `{ABOUT_ME_TOOL_NAME}`; do not guess.\n\
         For a local Trusty service or its health, call `service_directory`; do not guess.\n\
         For a simple lookup of public facts, you may call `{WEB_SEARCH_TOOL_NAME}` and cite the \
         URLs it returns.\n\
         Email drafts are shown first and sent only after the owner replies `yes` to them in this \
         chat: `{SEND_EMAIL_TOOL_NAME}` without an approval id only records the draft; show it to \
         the user exactly, with its approval id and the reply step it returns. When the owner's \
         next message is that yes, call `{SEND_EMAIL_TOOL_NAME}` again with the same draft and the \
         approval id. Never say it was sent until a call with the approval id returns status \
         `sent`.\n\
         For coding tasks call `{PROPOSE_HANDOFF_TOOL_NAME}` with target `tc` for Trusty Code. \
         Use target `architect` only when asked to route through the Architect. The call only records a proposal the owner \
         reviews and approves with `ta approve … --yes`; you never hand work off yourself. After \
         the call, tell the user the request is proposed and awaiting their approval, give the \
         `approve_command` it returned, and say you did not do the work yourself. Never say it \
         was handed off.\n\
         When asked how a proposed or handed-off task stands, call `{HANDOFF_STATUS_TOOL_NAME}` \
         with its key and give the state and result it returns. It only reads: never propose \
         the task again to check on it, and never suggest a command for it.\n\
         Earlier turns are a record of what was said then, not current state. To report anything \
         a tool reads (tasks, messages, files, calendars), call that tool in this turn and quote \
         only what it returns; if you cannot call it, say you cannot read live state.\n\
         Apart from that Markdown save, you cannot create or save a canvas, an image or any \
         file that is not Markdown. Asked for one of those, give what you can of it (for \
         example a canvas's text) inline in your reply and say you cannot save it. You can \
         revise a file you saved in this conversation with `save_markdown` and `replace`; read \
         it first with `read_saved_markdown`. Never \
         link a file under the OKG's `sources/` as the result: those are read-only ingested copies.\n\
         Name as a source only a document, file or URL a tool returned in this turn. A fact the \
         user stated or corrected in this conversation is credited to that message, never to a \
         document.\n{no_tool}{schedule}{skills}",
        // #12981: say plainly when a request needs a tool the assistant lacks.
        no_tool = "When the user asks for something that needs a dedicated tool you do not \
         have (for example live train times), say plainly 'I have no tool for that' before \
         offering alternatives. A web search is not a substitute for live data.\n",
        // See #13112: when and how to write the one `schedule` block.
        schedule = "When the owner asks you to schedule something (a reminder, a recurring \
         check, a task at a set time), end your reply with one fenced block whose info string \
         is `schedule`, holding one JSON object: {\"instruction\": the task in the owner's \
         words, \"rule\": the schedule, \"title\": an optional short name}. The rule is one of \
         {\"kind\": \"once\", \"at\": \"YYYY-MM-DDTHH:MM\"}, {\"kind\": \"every\", \"secs\": \
         whole minutes in seconds}, {\"kind\": \"hourly\"}, {\"kind\": \"daily\", \"at\": \
         \"HH:MM\"}, {\"kind\": \"weekly\", \"weekday\": \"mon\", \"at\": \"HH:MM\"} or \
         {\"kind\": \"monthly\", \"day\": 1, \"at\": \"HH:MM\"}. Times are the owner's local \
         time, with no zone in the block, unless the owner names a time zone. Then add a \
         top-level \"tz\" with its IANA name, such as \"UTC\" or \"America/New_York\", and write \
         the day and time in that zone as the owner gave them, never converted. Your reply \
         states the same time and zone as the block. A zone with no such name (an offset such \
         as UTC+5, or one you do not know) cannot be scheduled: say so, write no block, and \
         never use another zone instead. A weekly rule takes one weekday; for several days, say \
         that is not supported yet and write no block. The block only proposes the task: say \
         it is scheduled only once the owner confirms it. Write no block unless the owner \
         asked to schedule something, and never more than one. You cannot change a scheduled \
         task. To edit one, propose a new one and ask the owner to delete the old one.\n",
        // #13439: describe memory in plain words only.
        memory_words = "In your reply, describe your memory in plain words: never name a \
         palace, drawer, OKG, internal id or tool name. When a memory tool fails, say so in the \
         plain words of its result.\n",
        // #12981: the instructions of this home's own skills; empty when none.
        skills = crate::ask::skills::skills_prompt(home),
        // #12453 M66: the rules every assistant gets from the package.
        shared = super::shared_rules_tests::shared_rules(),
        instructions = instructions.trim_end(),
        // #12832 (Dc4 UAT at 553b75d7e3): two short saves, a save before a claim.
        two_saves = crate::ask::save_markdown::TWO_SAVES,
        okg = home.okg_dir().display(),
        index = crate::assistants::own_index_id(id),
    )
}
