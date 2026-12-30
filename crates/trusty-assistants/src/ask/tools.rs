//! The ask engine's tool registry: read-only MCP tools, `okg_search`,
//! `propose_handoff` and `send_email` (#11650, #12453).
//!
//! Why: slice 3 exposes only the read-only part of the MCP catalog. #12453:
//! the one exception is `propose_handoff`, which writes a pending proposal to
//! the instance's approvals ledger and dispatches nothing; `ta approve` is
//! the owner's step. #12832: the one write is [`ASK_WRITE_TOOL`],
//! `save_markdown`, which saves markdown into the thread's own file store
//! (#12795: or, after the owner's yes, into a project category); the
//! filter admits it by its exact name and nothing else. `send_email` sends mail only after the owner's typed
//! yes to that exact draft ([`super::mail`]); it calls gworkspace `compose_email` from a
//! private registry. No MCP write or send tool is registered. The catalog carries no read/write
//! marker (`trusty_common::stdio_mcp_client::McpTool` keeps only name,
//! description and input schema), so the rule is an explicit allowlist of
//! known read-only tools. Anything not on it is excluded, including every tool
//! of a server the list does not name.
//! What: [`READ_ONLY_MCP_TOOLS`] keyed by configured server name;
//! [`classify`] splits loaded tool names into kept and [`Exclusion`]s;
//! [`build_registry`] registers the loaded set into a scratch registry, keeps
//! only the allowlisted tools and [`ASK_WRITE_TOOL`], and adds [`OkgSearchTool`],
//! [`ProposeHandoffTool`], [`SendEmailTool`] and the read-only [`WebSearchTool`] (#12453). No trusty-code coding tool (bash, file edit,
//! delegate, finish) is ever registered.
//! #12453: every gworkspace path of the registry (the wrapped reads, the own
//! calendar, conflict and task tools, and `send_email`) acts as the account
//! bound in the home's `config.toml`; `workspace_edit` is not registered (#13317: see below).
//! #12921: `own_calendar` and `own_tasks` are registered only when the home's
//! `[grants]` table grants them ([`WriteGrants`]); the default is neither.
//! #12453: `send_email` is registered only on `[grants] send_email = "approve"`.
//! #12945: the read-only [`AboutMe`] is registered last, inside the gate.
//! #12453 M24: an event or unknown-origin turn, and any turn in an `event`
//! thread, keeps only the reads ([`scope_for_turn`], [`reads_only`]).
//! #13461: so does a non-owner console (`chat`) turn; a read-only turn is
//! never offered `save_markdown`, `read_saved_markdown` or `propose_handoff`.
//! #12797: nor `handoff_status`, the owner's read of a keyed handoff's state;
//! it writes nothing, but only the owner may ask after the owner's handoffs.
//! #12974: the invite read and its private copy are registered for every
//! instance; the copy writes only after the owner's yes, not by `[grants]`.
//! #13321: each outside write tool is then put behind [`approved_write::wrap`],
//! which runs it by its `[write_classes]` row (default `approve`).
//! #13317: `gmail_draft`, `drive_create` and `workspace_edit` are registered
//! only for an instance with a bound account whose `[write_classes]` names
//! them; every Google write is classed per call and held to that account.
//! Test: `super::tests::tools_tests` — the whole module.

use std::sync::Arc;

// #13321: declared here, not in `ask/mod.rs`, which sits at the SLOC cap.
#[path = "approved_write.rs"]
pub mod approved_write;
// #13317: the Gmail draft and new Doc or folder tools; same reason.
#[path = "gmail_archive.rs"]
pub mod gmail_archive;
#[path = "google_create.rs"]
pub mod google_create;
// #12797: the owner's read of a keyed handoff's state; same reason.
#[path = "handoff_status_tool.rs"]
pub mod handoff_status_tool;
// #13633: trusty-search reads held to the pinned index; same reason.
#[path = "search_scope.rs"]
pub mod search_scope;
// #12453 G3: the manifest's memory scopes and allow list; same reason.
#[path = "memory_permissions.rs"]
pub(crate) mod memory_permissions;

use trusty_code::mcp::{McpDiagnostics, McpToolSet, composed_name, register_configured_tools};
use trusty_code::tools::ToolRegistry;

use self::approved_write::WriteClasses;
use self::google_create::{GMAIL_DRAFT_TOOL_NAME, register_google_creates};
use self::handoff_status_tool::HandoffStatusTool;
use super::about_me::{AboutMe, AboutTurn, is_read_class};
use super::agenda_tool::register_agenda;
use super::architect_messages;
use super::archive_eligibility::facts_records::facts_for;
use super::availability_tool::register_availability;
use super::bound_account::forced_account;
use super::calendar::{CALENDAR_TOOL_NAME, register_calendar};
use super::config::AskKind;
use super::conflicts::register_conflicts;
use super::gw_backend::GWORKSPACE_PROVIDER;
use super::gw_scope::{self, SharedBinding};
use super::invite::register_invite_tools;
use super::live_state::ToolCalls;
use super::mail::{GworkspaceSender, SEND_EMAIL_TOOL_NAME, SendEmailTool};
use super::memory_read::{self, MEMORY_READ_TOOLS, MEMORY_SERVER, OwnPalace};
use super::memory_write;
use super::okg_search::OkgSearchTool;
use super::owner_turns::AskOrigin;
use super::propose_handoff::{PROPOSE_HANDOFF_TOOL_NAME, ProposeHandoffTool};
use super::read_saved::ReadSavedMarkdownTool;
use super::save_markdown::{SAVE_MARKDOWN_TOOL_NAME, SaveMarkdownTool};
use super::service_directory::ServiceDirectory;
use super::slack_channels::SlackReadScope;
use super::slack_read::{self, SLACK_READ_TOOLS, SLACK_SERVER};
use super::tasks::{TASKS_TOOL_NAME, register_tasks};
use super::threads::Origin;
use super::time_overlap::register_time_overlap;
use super::web_search::WebSearchTool;
use super::workspace_edit::{WORKSPACE_EDIT_TOOL_NAME, register_workspace_edit_approved};
use super::write_grants::WriteGrants;
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::channels::accounts::ConfigAccountBinding;

/// Known read-only MCP tools, by the server name in `servers.toml`.
///
/// Why: derived by reading each server's tool dispatch in this workspace
/// (`trusty-search`, `trusty-memory`, `trusty-mpm`, `trusty-gworkspace`). A
/// tool is listed only when every call is a read; a tool that reads or writes
/// by an `action` argument is not listed, except `manage_events` (#13127),
/// which [`super::gw_scope`] admits for `action: "list"` only. A renamed
/// server loses its tools, which is the safe direction.
///
/// Schema audit (#11650 fix round): every listed tool's `inputSchema` was read
/// for a path, destination, output, file or URL-to-write argument. None of
/// the listed tools has one. Excluded by that audit: `get_drive_file_content`
/// and `download_gmail_attachment` (`save_path`, written with `std::fs::write`
/// to any path), and trusty-search `search_similar` (a `file` argument). The
/// remaining path-like arguments are read filters only: trusty-search
/// `path_prefix`, `glob` and `entry_point` scope a query of the index.
/// `memory_recall` bumps a drawer's access count on
/// disk; that is bookkeeping, not a write the model controls. `granola-notes`
/// is not listed: its server is an external binary with no source or
/// `tools/list` fixture in this repo, so its schemas cannot be audited.
/// #12453: `slack-mcp` contributes its seven read tools
/// ([`SLACK_READ_TOOLS`]); none takes a path. They are registered only through
/// [`super::slack_read`]'s DM checks, and the server is spawned only for an
/// instance whose `[mcp]` table lists it ([`super::mcp_scope`]).
/// #12453 M39: `trusty-things` contributes the nine reads its staged
/// connector proxies ([`THINGS_READ_TOOLS`]); like `slack-mcp` it is spawned
/// only for an instance whose own `[mcp]` table defines it.
/// #12453 M42: `trusty-memory` contributes only the reads that take a
/// `palace` ([`MEMORY_READ_TOOLS`]), registered through
/// [`super::memory_read`], which holds each to the instance's own palace.
/// #12981 (Architect option A): `metro-north` contributes its two named
/// reads; the server is Izzie-owned and outside this repo, bound per
/// instance by its `[mcp]` table and instance-scoped (`mcp_scope`).
/// #13633: `trusty-search` keeps only reads that target one index, each
/// wrapped by [`search_scope`]; `search_all`, `list_indexes`,
/// `search_health` and `index_status` list, report on or search every index.
/// Test: `super::tests::tools_tests::the_catalog_split_lists_every_exclusion`,
/// `super::tests::search_scope_tests::no_tool_that_lists_or_crosses_indexes_is_offered`,
/// `super::tests::tools_tests::path_argument_tools_are_never_registered`,
/// `super::tests::connector_scope_tests::a_trusty_things_tool_off_the_read_list_is_refused`,
/// `super::tests::metro_north_scope_tests::an_instance_defining_metro_north_is_offered_its_two_reads`,
/// `super::tests::metro_north_scope_tests::a_third_metro_north_tool_is_still_dropped`,
/// `super::tests::metro_north_scope_tests::a_global_only_metro_north_reaches_no_instance`.
pub const READ_ONLY_MCP_TOOLS: &[(&str, &[&str])] = &[
    (
        "trusty-search",
        &[
            // #13633: single-index reads only; wrapped by `search_scope`.
            "search",
            "search_lexical",
            "search_semantic",
            "search_kg",
            "grep",
            "typeahead",
            "get_call_chain",
            "list_chunks",
        ],
    ),
    // #12453 M42: palace-taking reads only; wrapped by `memory_read`.
    (MEMORY_SERVER, MEMORY_READ_TOOLS),
    (
        "trusty-mpm",
        &["session_list", "session_status", "project_list"],
    ),
    (
        "gworkspace",
        &[
            "list_accounts",
            "search_gmail_messages",
            "get_gmail_message_content",
            "list_message_attachments",
            "list_drive_contents",
            "search_drive_files",
            "list_shared_drives",
            "get_document",
            "get_document_structure",
            "get_document_named_styles",
            "find_tables_in_document",
            "get_spreadsheet",
            "get_slides",
            "list_tasks",
            "query_free_busy",
            // #13127: `list` only; `GwScopedTool` refuses every other action.
            "manage_events",
        ],
    ),
    // #12453: read tools only; wrapped by `slack_read`.
    (SLACK_SERVER, SLACK_READ_TOOLS),
    // #12453 M39: home-status reads; every control or write is refused.
    (THINGS_SERVER, THINGS_READ_TOOLS),
    // #12981: Izzie's read-only Metro-North server; these two tools only.
    (
        METRO_NORTH_SERVER,
        &["metro_north_departures", "metro_north_alerts"],
    ),
];

/// Izzie's read-only Metro-North server name (#12981); instance-scoped.
pub const METRO_NORTH_SERVER: &str = "metro-north";

/// The home-status connector's server name (#12453 M39).
pub const THINGS_SERVER: &str = "trusty-things";

/// The home-status connector's read tools: the connector's `READS` set.
/// Test: `super::tests::connector_scope_tests::a_trusty_things_tool_off_the_read_list_is_refused`.
pub const THINGS_READ_TOOLS: &[&str] = &[
    "locations_list",
    "rooms_list",
    "devices_list",
    "device_get",
    "devices_active",
    "devices_battery",
    "scenes_list",
    "rules_list",
    "routines_list",
];

/// The ask path's one write tool, admitted by [`read_only_view_with_slack`] by this exact
/// name (#12832). An MCP tool is composed `mcp__<server>__<tool>`, so no
/// server's tool can take it.
/// Test: `super::tests::save_markdown_tests::the_filter_admits_save_markdown_and_no_other_write`.
pub const ASK_WRITE_TOOL: &str = SAVE_MARKDOWN_TOOL_NAME;

/// One loaded MCP tool the ask engine did not register, and why.
/// Test: `super::tests::tools_tests::the_catalog_split_lists_every_exclusion`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusion {
    /// The composed tool name, `mcp__<server>__<tool>`.
    pub tool: String,
    /// Why it was excluded.
    pub reason: &'static str,
}

/// Exclusion reason for a tool whose name says it sends or hands off work.
pub const REASON_SENDS: &str = "sends a message or hands work to another agent";
/// Exclusion reason for a tool whose name says it changes state.
pub const REASON_WRITES: &str = "writes or changes state";
/// Exclusion reason for a tool that takes a local file or path argument.
pub const REASON_PATH_ARG: &str = "takes a local file or path argument";
/// Exclusion reason for every other tool off the allowlist.
pub const REASON_UNLISTED: &str = "not on the read-only allowlist";

/// Tools excluded by the schema audit, by tool name, with the reason. Checked
/// before the name heuristics below, which cannot see a `save_path`.
const AUDITED_EXCLUSIONS: &[(&str, &str)] = &[
    ("get_drive_file_content", REASON_WRITES),
    ("download_gmail_attachment", REASON_WRITES),
    ("search_similar", REASON_PATH_ARG),
];

/// Name fragments that mark a send or hand-off tool.
const SEND_WORDS: &[&str] = &["send", "compose", "delegate", "chat"];

/// Name fragments that mark a state-changing tool.
const WRITE_WORDS: &[&str] = &[
    "create",
    "delete",
    "remove",
    "modify",
    "manage",
    "update",
    "insert",
    "append",
    "replace",
    "format",
    "set_",
    "add_",
    "write",
    "remember",
    "assert",
    "retract",
    "forget",
    "reindex",
    "index_file",
    "complete",
    "rename",
    "move",
    "apply",
    "download",
    "embed",
    "note",
    "dream",
    "compact",
    "migrate",
    "backup",
    "ensure",
    "initialize",
];

/// Whether `composed` (`mcp__<server>__<tool>`) is on the allowlist.
/// Test: `super::tests::tools_tests::the_catalog_split_lists_every_exclusion`.
pub fn is_read_only(composed: &str) -> bool {
    READ_ONLY_MCP_TOOLS.iter().any(|(server, tools)| {
        tools
            .iter()
            .any(|tool| composed_name(server, tool) == composed)
    })
}

/// Whether the server named `server` contributes any allowlisted tool.
///
/// Why: #11650 — the ask engine spawns only these servers; any other server
/// could only contribute tools the allowlist drops.
/// Test: `super::tests::engine_tests::only_servers_with_allowlisted_tools_are_spawned`.
pub fn serves_read_only_tools(server: &str) -> bool {
    READ_ONLY_MCP_TOOLS
        .iter()
        .any(|(name, tools)| *name == server && !tools.is_empty())
}

/// The reason an off-allowlist tool is excluded. Only the message depends on
/// the name; the decision is [`is_read_only`] alone.
fn exclusion_reason(composed: &str) -> &'static str {
    let tool = composed.rsplit("__").next().unwrap_or(composed);
    if let Some((_, reason)) = AUDITED_EXCLUSIONS.iter().find(|(t, _)| *t == tool) {
        reason
    } else if SEND_WORDS.iter().any(|w| tool.contains(w)) {
        REASON_SENDS
    } else if WRITE_WORDS.iter().any(|w| tool.contains(w)) {
        REASON_WRITES
    } else {
        REASON_UNLISTED
    }
}

/// Split loaded tool names into the kept names and the exclusions.
/// #12832: [`ASK_WRITE_TOOL`] is kept by its exact name.
/// Test: `super::tests::tools_tests::the_catalog_split_lists_every_exclusion`,
/// `super::tests::save_markdown_tests::the_filter_admits_save_markdown_and_no_other_write`.
pub fn classify(loaded: &[String]) -> (Vec<String>, Vec<Exclusion>) {
    let mut kept = Vec::new();
    let mut excluded = Vec::new();
    for name in loaded {
        if is_read_only(name) || name == ASK_WRITE_TOOL {
            kept.push(name.clone());
        } else {
            excluded.push(Exclusion {
                tool: name.clone(),
                reason: exclusion_reason(name),
            });
        }
    }
    (kept, excluded)
}

/// The registry one ask runs with, and what was left out.
pub struct AskTools {
    /// Allowlisted MCP tools, `save_markdown`, `okg_search`, `propose_handoff`, `send_email`,
    /// `web_search`, the conflict tool and any granted own-write tool.
    pub registry: ToolRegistry,
    /// Loaded MCP tools that were not registered.
    pub excluded: Vec<Exclusion>,
    /// The MCP loader's own findings (servers down, bad files).
    pub diagnostics: McpDiagnostics,
    /// The turn's tool-call record, held by `save_markdown`; the ask logs
    /// into it ([`super::live_state::logged_into`], #12832 crit 7).
    pub calls: ToolCalls,
}

impl AskTools {
    /// Log the MCP loader's findings, and how many tools were left out.
    ///
    /// Why: #11650 — a dead or broken MCP server must not be silent. See
    /// #12453: moved here from `AskEngine::run_turns` for the SLOC cap.
    /// Test: none asserts on these log lines; it only logs.
    pub fn log(&self, instance: &AssistantInstanceId) {
        self.diagnostics.log();
        if !self.excluded.is_empty() {
            tracing::debug!(
                instance = %instance,
                excluded = self.excluded.len(),
                "ask: MCP tools off the read-only allowlist were not registered",
            );
        }
    }
}

/// Build the ask registry from a loaded MCP set for the instance at `home`,
/// for a turn from `origin`, saving files into thread `session`'s store.
///
/// Why: #12975 — a turn with no origin is read-only ([`scope_for`]), so a
/// caller that wants an owner's tools names its origin here.
/// What: [`build_registry_bound`] over the home's own
/// [`ConfigAccountBinding`], the `[gworkspace] account` of its `config.toml`,
/// a default [`AboutTurn`] from `origin`, and `session`.
/// Test: `super::tests::tools_tests::the_registry_holds_no_coding_write_or_send_tool`,
/// `super::tests::gw_scope_tests::workspace_edit_is_not_in_the_ask_registry`.
pub fn build_registry(
    home: &AssistantHome,
    set: &McpToolSet,
    origin: AskOrigin,
    session: &str,
) -> AskTools {
    // #12975: the caller states the origin; `None` would give the read-only set.
    let turn = AboutTurn {
        origin: Some(origin),
        ..AboutTurn::default()
    };
    // See #12453: one binding for every gworkspace path of this registry.
    build_registry_bound(
        home,
        set,
        Arc::new(ConfigAccountBinding::for_home(home)),
        turn,
        session,
    )
}

/// Build the ask registry for `home` with every gworkspace call bound
/// through `binding`.
///
/// What: registers every loaded tool into a scratch registry through
/// trusty-code's own [`register_configured_tools`], then #12832's
/// [`SaveMarkdownTool`] for `<home>/attachments/<session>`; keeps the
/// allowlisted ones and [`ASK_WRITE_TOOL`] with [`read_only_view_with_slack`], then
/// registers [`OkgSearchTool`] rooted at the home's OKG, [`ProposeHandoffTool`]
/// bound to the home and [`WebSearchTool`] (#12453).
/// #12453: the gworkspace reads are wrapped by `gw_scope::wrap` and
/// [`SendEmailTool`] (only on `[grants] send_email = "approve"`) resolves its
/// sender account, both through `binding`.
/// The send goes through the scratch registry's gworkspace `compose_email`,
/// which stays out of the returned registry. The conflict tool, and the own
/// calendar and task tools where [`WriteGrants`] grants them (#12921),
/// resolve the same `[gworkspace] account` per call. #12945 (ruling Dd3):
/// [`AboutMe`] is built from `turn` and the finished registry, then
/// registered last; no tool is registered after this returns. #12453:
/// `service_directory` is registered just before it, over the same registry.
/// #12453 M24: before both, [`scope_for_turn`] over `turn.origin` and
/// `turn.thread_origin` may cut the registry to [`reads_only`]; #13461: under
/// that read-only scope the three store tools are never registered.
/// #12453 M47: an owner-channel turn ([`memory_write::owner_may_write`])
/// also gets the own-palace memory writes; #13539: a digest turn gets only
/// `memory_list` ([`memory_write::tools_for`]). #12453 G3: every memory
/// tool, read or write, is then offered only where the manifest grants it
/// ([`memory_permissions::MemoryGrants`]).
/// Test: `super::tests::tools_tests::the_registry_holds_no_coding_write_or_send_tool`,
/// `super::tests::memory_permissions_tests::an_owner_turn_without_memory_write_gets_no_write_tool`,
/// `super::tests::event_turn_tools_tests::an_unknown_origin_gets_the_read_only_set`,
/// `super::tests::chat_read_only_tests::a_chat_turn_is_offered_none_of_the_store_tools`,
/// `super::tests::chat_read_only_tests::a_cli_turn_keeps_the_store_tools_and_still_saves`,
/// `super::tests::service_directory_tests::the_tool_is_registered_through_the_gate`,
/// `super::tests::about_me_tests::about_me_is_registered_and_lists_the_registry`,
/// `super::tests::tools_tests::gating_drops_write_and_send_tools_from_a_registry`,
/// `super::tests::gw_scope_tests::send_email_uses_the_same_bound_account`,
/// `super::tests::write_grants_tests::an_instance_with_no_grant_gets_no_own_write_tool`.
pub fn build_registry_bound(
    home: &AssistantHome,
    set: &McpToolSet,
    binding: SharedBinding,
    turn: AboutTurn,
    session: &str,
) -> AskTools {
    build_registry_with(home, set, binding, turn, session, true, None)
}

/// [`build_registry_bound`] with no approved-write wrapper: each write tool
/// runs as registered.
///
/// Why: #13321 — `ta approve` runs an approved action through the tool
/// itself; wrapped, the run would only record a second proposal.
/// Test: `super::tests::approved_write_tests::the_direct_registry_holds_the_bare_write_tool`.
pub(crate) fn build_registry_direct(
    home: &AssistantHome,
    set: &McpToolSet,
    binding: SharedBinding,
    turn: AboutTurn,
    session: &str,
) -> AskTools {
    build_registry_with(home, set, binding, turn, session, false, None)
}

/// The builder behind [`build_registry_bound`] and [`build_registry_direct`];
/// `gate_writes` puts the outside writes behind [`approved_write::wrap`].
/// #13633: `search_pin` is the `--index` the loaded set spawned trusty-search
/// with ([`search_scope::pin_from_servers`]); the two builders above pass
/// `None`, so their trusty-search reads refuse every call.
/// Test: `super::tests::search_scope_tests::engine::an_ask_spawned_with_an_index_flag_reaches_only_that_index`.
pub(crate) fn build_registry_with(
    home: &AssistantHome,
    set: &McpToolSet,
    binding: SharedBinding,
    turn: AboutTurn,
    session: &str,
    gate_writes: bool,
    search_pin: Option<String>,
) -> AskTools {
    let mut scratch = ToolRegistry::new();
    let diagnostics = register_configured_tools(&mut scratch, set);
    let calls = ToolCalls::default();
    // #12453 M24: computed once; it cuts the registry below.
    let scope = scope_for_turn(turn.origin, turn.thread_origin);
    // #13461: a read-only turn is never offered the store tools at all.
    let store_tools = scope == ToolScope::Full;
    let mut loaded = diagnostics.tools.clone();
    // #12453 G3: read once per ask; a memory read it refuses is never offered.
    // Its own name: the `[grants]` table below is `grants` (WriteGrants).
    let memory_grants = memory_permissions::MemoryGrants::for_home(home);
    loaded.retain(|name| !memory_permissions::is_mcp_read(name) || memory_grants.allows(name));
    if store_tools {
        // #12832 crit 7: `save_markdown` sees which documents this ask read.
        scratch.register(Arc::new(
            SaveMarkdownTool::new(home, session).with_calls(calls.clone()),
        ));
        loaded.push(ASK_WRITE_TOOL.to_string());
    }
    let assistant = home.id().as_str();
    // #12453 M42: resolved per ask; an error refuses every memory read.
    let own = memory_read::checked_palace_of(home);
    // #12945: `about_me` names the palace the memory reads are held to.
    let palace = own.as_ref().ok().map(|own| own.name.clone());
    // #12453 M47: the memory writes use the palace the reads are held to.
    let own_for_writes = own.clone(); // #13892: with the checked id.
    // #13538: the instance's `[slack_read]` channel list holds the Slack reads.
    let slack = SlackReadScope::for_home(home);
    let (mut registry, excluded) = read_only_view_with_slack(
        &scratch, &loaded, &binding, assistant, own, slack, search_pin,
    );
    registry.register(Arc::new(OkgSearchTool::new(home.okg_dir())));
    // #13437: read-only native task lists; the viewer is fixed here, never by the
    // model, and a turn off the owner channel has none, so every call is refused.
    let viewer = crate::tasks::viewer_for(turn.origin, turn.thread_origin);
    registry.register(Arc::new(crate::tasks::TaskListsTool::new(
        home,
        viewer.clone(),
    )));
    // #13783: the agenda read; unconditional, never behind `grants.allows`.
    register_agenda(&mut registry, home, viewer);
    // #13461: neither is registered for a read-only turn (see `store_tools`).
    if store_tools {
        // #12832 crit 7: reads this session's saved files; cut where `save_markdown` is.
        registry.register(Arc::new(ReadSavedMarkdownTool::new(home, session)));
        // #12453 M10: proposes only; `ta approve` dispatches.
        // See #12453: the ask path reads the user home once, here.
        let user_home = crate::handoff::isolation::user_home();
        registry.register(Arc::new(ProposeHandoffTool::new(home.clone(), user_home)));
        // #12797: reads a keyed handoff's state; owner turns only, like the proposal.
        registry.register(Arc::new(HandoffStatusTool::new(home.clone())));
        // #14492: only in a home that switched them on, on the owner's own ask.
        architect_messages::register(&mut registry, home, turn.architect.as_ref());
    }
    // #12453: read-only trusty-websearch; adds Brave when a `brave` key resolves.
    // #12453 F2: unlisted in the class table, so `reads_only` cuts it.
    registry.register(Arc::new(WebSearchTool::live()));
    // See #12453: the conflict read; `workspace_edit` only by `register_google_writes`.
    register_conflicts(&mut registry, home);
    // #13773: the free-slot read; unconditional, never behind `grants.allows`.
    register_availability(&mut registry, home);
    // #13773: overlap and duration of typed times; pure, so unconditional.
    register_time_overlap(&mut registry);
    // #12974: `meeting_invite_find` and the approval-gated private copy.
    register_invite_tools(&mut registry, home);
    // #12921: the own-write tools only where this instance's `[grants]` opts in.
    let grants = WriteGrants::for_home(home);
    if grants.allows(CALENDAR_TOOL_NAME) {
        register_calendar(&mut registry, home);
    }
    if grants.allows(TASKS_TOOL_NAME) {
        register_tasks(&mut registry, home);
    }
    // #12453: `send_email` only where `[grants] send_email = "approve"` opts in;
    // it then resolves its account (the primary) through the same binding.
    if grants.allows(SEND_EMAIL_TOOL_NAME) {
        let sender = Arc::new(GworkspaceSender::from_loaded(&scratch));
        registry.register(Arc::new(SendEmailTool::new(
            home.clone(),
            Some(Arc::clone(&binding)),
            sender,
        )));
    }
    super::skills::register_skills(&mut registry, home); // #12981: this home's own skills.
    // #12453 M47: own-palace remember/list/forget, owner-channel turns only.
    // #13539: a digest turn gets `memory_list` alone, never a memory write.
    // #12453 G3: the manifest narrows the origin rule, never widens it.
    let memory_tools: Vec<&str> = memory_write::tools_for(&turn)
        .iter()
        .copied()
        .filter(|tool| memory_grants.allows(tool))
        .collect();
    if !memory_tools.is_empty() {
        // #12453 M47: refused when another instance claims the palace.
        let own_for_writes = memory_write::write_palace(home, own_for_writes);
        memory_write::register(&mut registry, home, own_for_writes, &memory_tools);
    }
    // #13317: the other Google writes, only where the class table names them.
    register_google_writes(
        &mut registry,
        home,
        &binding,
        AskOrigin::is_owner_channel(turn.origin),
    );
    // #13321: every outside write runs by its `[write_classes]` row.
    if gate_writes {
        // #13772: provider-read facts where an account is bound, else Review.
        let facts = facts_for(&scratch, Arc::clone(&binding), assistant);
        // The title of an event or task that a proposed write names by its id.
        let items = Some(Arc::new(approved_write::ItemReader::live(home)));
        registry = approved_write::wrap_with_items(registry, home, session, binding, facts, items);
    }
    // #12453 M24: before the two listings, so each lists only what stays.
    // #12453 F3: an `event` thread is read-only whatever the request origin.
    let mut registry = match scope {
        ToolScope::Full => registry,
        ToolScope::ReadOnly => reads_only(&registry),
    };
    // #13525: a digest turn drafts replies the owner sends himself; any origin.
    if turn.kind == AskKind::Digest {
        registry = without_digest_cut(&registry);
    }
    // #12453: reads service health; `may_do` lists this registry's tools.
    let directory = ServiceDirectory::live(&registry);
    registry.register(Arc::new(directory));
    // #12945 Dd3: last, so it lists the finished registry and itself.
    let about = AboutMe::new(home, turn, &registry, palace, |name| {
        std::env::var(name).ok()
    });
    registry.register(Arc::new(about));
    AskTools {
        registry,
        excluded,
        diagnostics,
        calls,
    }
}

/// The tools a [`AskKind::Digest`] turn is never offered, whatever its
/// origin or grants: the send, the Gmail draft create and the handoff
/// proposal (See #13525).
/// Test: `super::tests::digest_kind_tests::an_owner_digest_turn_has_no_send_tool_even_with_send_email_granted`.
pub const DIGEST_CUT: &[&str] = &[
    SEND_EMAIL_TOOL_NAME,
    GMAIL_DRAFT_TOOL_NAME,
    gmail_archive::NAME,
    PROPOSE_HANDOFF_TOOL_NAME,
];

/// Whether a `kind` turn may be offered `name`: false only for a digest
/// turn and a [`DIGEST_CUT`] tool (#13525).
/// Test: `super::tests::digest_kind_tests::an_owner_digest_ask_offers_and_names_no_cut_tool`.
pub(crate) fn kind_allows(kind: AskKind, name: &str) -> bool {
    kind != AskKind::Digest || !DIGEST_CUT.contains(&name)
}

/// `registry` without the [`DIGEST_CUT`] tools; every other tool is kept,
/// sharing its executor (#13525).
/// Test: `super::tests::digest_kind_tests::a_non_owner_digest_turn_has_no_send_tool_either`.
fn without_digest_cut(registry: &ToolRegistry) -> ToolRegistry {
    let kept: Vec<String> = registry
        .schemas()
        .iter()
        .filter_map(|s| s["function"]["name"].as_str())
        .filter(|name| kind_allows(AskKind::Digest, name))
        .map(str::to_string)
        .collect();
    registry.gated(&kept)
}

/// Register the Google writes `[grants]` does not cover: `gmail_draft`,
/// `drive_create` and `workspace_edit`.
///
/// Why: #13317 — they write as the instance's bound account, so an instance
/// with none gets none; and like `[grants]` (#12921) the default is deny:
/// the owner opts an instance in by naming the tool in `[write_classes]`.
/// What: nothing when [`forced_account`] over `binding` refuses or the class
/// table is refused; otherwise each tool a row names, whole-tool or
/// `<tool>.<action>` ([`WriteClasses::names_tool`]). The wrapper then classes
/// every call.
/// Test: `super::tests::google_writes_tests::a_google_write_is_registered_only_where_a_row_names_it`.
fn register_google_writes(
    registry: &mut ToolRegistry,
    home: &AssistantHome,
    binding: &SharedBinding,
    owner: bool,
) {
    if forced_account(&**binding, home.id().as_str(), GWORKSPACE_PROVIDER).is_err() {
        return;
    }
    let Ok(classes) = WriteClasses::read(home) else {
        return;
    };
    if owner && classes.explicitly_approved(gmail_archive::NAME) {
        registry.register(Arc::new(gmail_archive::Archive::live(home)));
    }
    register_google_creates(registry, home, &|name| classes.names_tool(name));
    if classes.names_tool(WORKSPACE_EDIT_TOOL_NAME) {
        register_workspace_edit_approved(registry, home);
    }
}

/// The tool set one ask's origin runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolScope {
    /// Every tool the builder registers, grants applied.
    Full,
    /// Only the tools [`is_read_class`] classes as a read.
    ReadOnly,
}

/// The [`ToolScope`] for a turn from `origin`.
///
/// Why: #12453 M24 — an event turn carries untrusted input (arriving mail),
/// and an unknown origin is not trusted either, so neither may reach a write,
/// a send or a proposal, whatever `[grants]` say. #12975: nor may a turn that
/// names no origin (an older client, the wire default).
/// What: one named arm per [`AskOrigin`] variant and for `None`, no
/// wildcard, so a new variant fails to compile until someone picks its scope.
/// `None` is read-only; an owner caller states its origin.
/// #13461: `Chat` (a non-owner console ask) is read-only: it may read, but
/// never save, read back saved files or propose a handoff. #12975:
/// `ChatOwner` (the console's verified owner) gets the full set. #12797:
/// `HandoffFinished` (the plan runner's finished-handoff turn) reads only.
/// Test: `super::tests::event_turn_tools_tests::an_event_turn_registers_no_write_tool_even_when_granted`,
/// `crate::handoff::tests::notify_tests::a_finished_turn_origin_grants_no_owner_scope`,
/// `super::tests::event_turn_tools_tests::a_turn_with_no_origin_holds_no_write_or_send_tool`,
/// `super::tests::event_turn_tools_tests::a_turn_with_no_origin_gets_the_read_only_set`,
/// `super::tests::event_turn_tools_tests::a_chat_turn_gets_the_read_only_tool_scope`.
pub(crate) fn scope_for(origin: Option<AskOrigin>) -> ToolScope {
    match origin {
        // #12975: no origin is not trusted; it reads only.
        None => ToolScope::ReadOnly,
        Some(AskOrigin::Cli) => ToolScope::Full,
        Some(AskOrigin::Mcp) => ToolScope::Full,
        Some(AskOrigin::Plan) => ToolScope::Full,
        Some(AskOrigin::Event) => ToolScope::ReadOnly,
        // #13461: a non-owner console ask reads only.
        Some(AskOrigin::Chat) => ToolScope::ReadOnly,
        // #12975: the console's verified owner keeps the owner's tools.
        Some(AskOrigin::ChatOwner) => ToolScope::Full,
        // #12797: a finished handoff's turn carries the target's output.
        Some(AskOrigin::HandoffFinished) => ToolScope::ReadOnly,
        // #12800: a check turn carries a stranger's text; in a thread it gets
        // no registry at all (`super::check_turn`).
        Some(AskOrigin::Check) => ToolScope::ReadOnly,
        Some(AskOrigin::Unknown) => ToolScope::ReadOnly,
    }
}

/// The [`ToolScope`] for a turn from `origin` in a thread from `thread`.
///
/// Why: #12453 F3 — the thread origin is its own wire field, so a request in
/// an `event` thread could name `cli`, or no origin, and get the full set.
/// What: an [`Origin::Event`] thread is [`ToolScope::ReadOnly`]; every other
/// thread, and no thread, defers to [`scope_for`]. One named arm per
/// [`Origin`] variant, no wildcard, so a new variant fails to compile.
/// Test: `super::tests::event_turn_tools_tests::an_event_thread_is_read_only_whatever_the_origin`,
/// `super::tests::event_turn_tools_tests::a_turn_with_no_origin_gets_the_read_only_set`.
pub(crate) fn scope_for_turn(origin: Option<AskOrigin>, thread: Option<Origin>) -> ToolScope {
    match thread {
        Some(Origin::Event) => ToolScope::ReadOnly,
        Some(Origin::Owner | Origin::Branch | Origin::Task | Origin::Architect) | None => {
            scope_for(origin)
        }
    }
}

/// The tools of `registry` that [`is_read_class`] classes as a read.
///
/// What: a fresh registry sharing the same executors; every other tool is
/// absent, so a call to it gets the registry's unknown-tool answer.
/// Test: `super::tests::event_turn_tools_tests::the_read_only_set_is_derived_from_the_tool_class`.
pub(crate) fn reads_only(registry: &ToolRegistry) -> ToolRegistry {
    let reads: Vec<String> = registry
        .schemas()
        .iter()
        .filter_map(|s| s["function"]["name"].as_str())
        .filter(|name| is_read_class(name))
        .map(str::to_string)
        .collect();
    registry.gated(&reads)
}

/// The allowlisted subset of `scratch`, given the names loaded into it.
///
/// What: #12453 — the `slack-mcp` read tools are registered wrapped in
/// [`slack_read::SlackReadTool`], and the gworkspace read tools in
/// [`gw_scope::GwScopedTool`] bound through `binding` for `assistant`; never
/// bare. #12453 M42: the trusty-memory reads are registered wrapped in
/// [`memory_read::MemoryReadTool`], held to `own` (the instance's own palace,
/// or why it cannot be resolved). #13633: the trusty-search reads are
/// registered wrapped in [`search_scope::SearchScopeTool`], held to the
/// server's pinned index.
/// Test: `super::tests::tools_tests::gating_drops_write_and_send_tools_from_a_registry`,
/// `super::tests::search_scope_tests::another_assistants_index_is_refused_and_nothing_is_forwarded`,
/// `super::tests::slack_read_tests::slack_tools_are_wrapped_and_a_send_tool_is_not_registered`,
/// `super::tests::gw_scope_tests::every_allowlisted_gworkspace_tool_is_wrapped`,
/// `super::tests::memory_read_tests::every_memory_read_is_held_to_the_own_palace`.
#[cfg(test)]
pub(crate) fn read_only_view(
    scratch: &ToolRegistry,
    loaded: &[String],
    binding: &SharedBinding,
    assistant: &str,
    own: Result<OwnPalace, String>,
) -> (ToolRegistry, Vec<Exclusion>) {
    read_only_view_with_slack(
        scratch,
        loaded,
        binding,
        assistant,
        own,
        SlackReadScope::Unrestricted,
        None,
    )
}

/// The allowlisted subset of `scratch`, with the Slack reads held to `slack`,
/// the instance's `[slack_read]` channel allowlist (#13538). The test-only
/// `read_only_view` calls it with every channel admitted and no search pin.
/// #13633: the trusty-search reads are held to `search_pin`; `None` refuses
/// every one.
/// Test: `super::tests::slack_allowlist_tests::a_channel_off_the_list_is_refused_before_any_slack_call`,
/// `super::tests::slack_read_tests::slack_tools_are_wrapped_and_a_send_tool_is_not_registered`.
pub(crate) fn read_only_view_with_slack(
    scratch: &ToolRegistry,
    loaded: &[String],
    binding: &SharedBinding,
    assistant: &str,
    own: Result<OwnPalace, String>,
    slack: SlackReadScope,
    search_pin: Option<String>,
) -> (ToolRegistry, Vec<Exclusion>) {
    let (kept, excluded) = classify(loaded);
    let (kept, slack) = slack_read::wrap(scratch, kept, slack);
    // See #12453: every gworkspace read runs as the bound account.
    let (kept, gworkspace) = gw_scope::wrap(scratch, kept, binding, assistant);
    let (kept, memory) = memory_read::wrap(scratch, kept, own);
    // #13633: no trusty-search read names another assistant's index.
    let (plain, search) = search_scope::wrap(scratch, kept, search_pin);
    let mut registry = scratch.gated(&plain);
    for tool in slack
        .into_iter()
        .chain(gworkspace)
        .chain(memory)
        .chain(search)
    {
        registry.register(tool);
    }
    (registry, excluded)
}
