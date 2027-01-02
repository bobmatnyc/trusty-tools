//! The `about_me` tool: an assistant's read-only view of its own setup
//! (#12945).
//!
//! Why: an assistant could not say which model drives it, so it guessed.
//! Owner ruling Dd3 (2026-12-07): one `about_me` tool, registered through the
//! gate ([`super::tools::build_registry_bound`]); `client_surface` is
//! display-only and never a trust input.
//! What: [`AboutTurn`] is what the engine knows of one ask (resolved limits,
//! kind, origin, client surface). [`AboutMe`] is built from it and the
//! finished registry, and answers with one JSON object of sections,
//! capped at [`MAX_ABOUT_ME_BYTES`]. It never prints an environment value, a
//! key, an absolute path or another instance's id: the mock-LLM switch shows
//! only as `set` or `unset`, and the palace is the one the memory reads are
//! held to. [`ClientSurface`] is read only by `AboutMe::turn_section`.
//! Test: `super::tests::about_me_tests` — the whole module.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::agenda_tool::AGENDA_TOOL_NAME;
use super::architect_messages::{
    ARCHITECT_REQUESTS_TOOL_NAME, ArchitectOffer, MESSAGE_ARCHITECT_TOOL_NAME,
};
use super::archive_eligibility::MAIL_LABEL_TOOLS;
use super::availability_tool::AVAILABILITY_TOOL_NAME;
use super::calendar::CALENDAR_TOOL_NAME;
use super::config::{
    AskKind, AskLimits, DEFAULT_MAX_REPLAY_CHARS, DEFAULT_MAX_REPLAY_TURNS, DEFAULT_MAX_TURNS,
    DEFAULT_TIMEOUT_SECS,
};
use super::conflicts::CONFLICTS_TOOL_NAME;
use super::gw_scope::SharedBinding;
use super::invite::COPY_TOOL_NAME;
use super::mail::SEND_EMAIL_TOOL_NAME;
use super::memory_write::{
    MEMORY_FORGET_TOOL_NAME, MEMORY_LIST_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME,
};
use super::okg_search::OKG_SEARCH_TOOL_NAME;
use super::owner_turns::{AskOrigin, AskTurn};
use super::propose_handoff::PROPOSE_HANDOFF_TOOL_NAME;
use super::service_directory::SERVICE_DIRECTORY_TOOL_NAME;
use super::shared_mcp::LoadedMcp;
use super::skills::catalog::NATIVE_TOOLS;
use super::tasks::TASKS_TOOL_NAME;
use super::threads::Origin;
use super::time_overlap::TIME_OVERLAP_TOOL_NAME;
use super::tools::google_create::{DRIVE_CREATE_TOOL_NAME, GMAIL_DRAFT_TOOL_NAME};
use super::tools::handoff_status_tool::HANDOFF_STATUS_TOOL_NAME;
use super::tools::{AskTools, build_registry_with, is_read_only};
use super::workspace_edit::WORKSPACE_EDIT_TOOL_NAME;
use crate::agents::FALLBACK_MODEL;
use crate::assistants::AssistantHome;
use crate::build_info;
use crate::channels::accounts::ConfigAccountBinding;
use crate::tasks::TASK_LISTS_TOOL_NAME;

/// The tool's name.
pub const ABOUT_ME_TOOL_NAME: &str = "about_me";

/// Largest `about_me` reply, in bytes; the tool list is cut to fit.
pub const MAX_ABOUT_ME_BYTES: usize = 4096;

/// The md-write tool's name (Dc4, #12832), classed `write` once it registers.
const SAVE_MARKDOWN_TOOL_NAME: &str = "save_markdown";

/// The UI family a client reports for one ask (#12945).
///
/// Why: the owner asks "how am I connected?"; only the client knows. The
/// value is client-reported, so it is display-only: no gate reads it.
/// What: lower-case on the wire. A value this build does not know reads as
/// [`ClientSurface::Unknown`], so the caller's text never reaches a reply.
/// Test: `super::tests::about_me_tests::an_unknown_surface_prints_unknown_not_the_callers_text`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientSurface {
    /// The macOS app.
    Macos,
    /// The iPhone app.
    Iphone,
    /// The iPad app.
    Ipad,
    /// An iOS client that does not say which device.
    Ios,
    /// The Tauri desktop shell.
    Tauri,
    /// A web browser.
    Web,
    /// The terminal UI.
    Tui,
    /// Any value this build does not know.
    #[serde(other)]
    Unknown,
}

impl ClientSurface {
    /// The lower-case name, as on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Iphone => "iphone",
            Self::Ipad => "ipad",
            Self::Ios => "ios",
            Self::Tauri => "tauri",
            Self::Web => "web",
            Self::Tui => "tui",
            Self::Unknown => "unknown",
        }
    }
}

/// What the engine knows of one ask, handed to the registry builder.
///
/// What: the resolved [`AskLimits`] (model included), the [`AskKind`], the
/// request's [`AskOrigin`], its [`ClientSurface`] and the [`Origin`] of the
/// thread it runs in (#12453 F3). [`Default`] is a plain
/// ask with the crate defaults and no origin or surface, for callers outside
/// an ask; #12975: with no origin its registry is read-only.
/// Test: `super::tests::about_me_tests::about_me_is_registered_and_lists_the_registry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AboutTurn {
    /// The resolved limits and model.
    pub limits: AskLimits,
    /// What the ask is for.
    pub kind: AskKind,
    /// The entry point the ask came through.
    pub origin: Option<AskOrigin>,
    /// The client-reported surface; display only.
    pub client_surface: Option<ClientSurface>,
    /// The origin of the thread the ask runs in; `None` for a plain ask.
    // #12453 F3: an `event` thread cuts the registry whatever `origin` says.
    pub thread_origin: Option<Origin>,
    /// #14492: what the turn may do with the Architect; `None` is nothing.
    pub architect: Option<ArchitectOffer>,
}

impl Default for AboutTurn {
    fn default() -> Self {
        Self {
            limits: AskLimits {
                model: FALLBACK_MODEL.to_string(),
                max_turns: DEFAULT_MAX_TURNS,
                timeout_secs: DEFAULT_TIMEOUT_SECS,
                max_replay_turns: DEFAULT_MAX_REPLAY_TURNS,
                max_replay_chars: DEFAULT_MAX_REPLAY_CHARS,
                base_url: None,
                local_only: false,
            },
            kind: AskKind::Ask,
            origin: None,
            client_surface: None,
            thread_origin: None,
            architect: None,
        }
    }
}

/// One part of the `about_me` reply, named by the `section` argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Model,
    Build,
    Tools,
    Palace,
    Connectors,
    Limits,
    Turn,
}

impl Section {
    /// Every section, in reply order.
    const ALL: [Self; 7] = [
        Self::Model,
        Self::Build,
        Self::Tools,
        Self::Palace,
        Self::Connectors,
        Self::Limits,
        Self::Turn,
    ];

    /// The argument value and reply key.
    fn name(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Build => "build",
            Self::Tools => "tools",
            Self::Palace => "palace",
            Self::Connectors => "connectors",
            Self::Limits => "limits",
            Self::Turn => "turn",
        }
    }
}

/// The read-only `about_me` tool, holding a snapshot taken for one ask.
///
/// Why: built inside the gate, it can describe only the registry and home it
/// was built with; it takes no path and no instance id.
/// What: see the module doc. The thread id is read at call time from the
/// engine's turn (`AskTurn::current_thread_id`).
/// Test: `super::tests::about_me_tests` — the whole module.
pub struct AboutMe {
    assistant: String,
    turn: AboutTurn,
    provider: String,
    mock_llm: bool,
    /// Every registered tool name, `about_me` included, sorted.
    tools: Vec<String>,
    palace: Option<String>,
    connectors: Vec<String>,
}

impl AboutMe {
    /// The tool for `home`, listing `registry` plus itself.
    ///
    /// What: `env` is read for the mock-LLM switch only, and only whether it
    /// is set is kept; production passes the process environment. MCP
    /// connectors are the server names of the registered `mcp__<server>__*`
    /// tools.
    /// Test: `super::tests::about_me_tests::no_secret_path_or_other_instance_reaches_the_output`.
    pub fn new(
        home: &AssistantHome,
        turn: AboutTurn,
        registry: &ToolRegistry,
        palace: Option<String>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let mut tools: Vec<String> = registry
            .schemas()
            .iter()
            .filter_map(|s| s["function"]["name"].as_str().map(str::to_string))
            .collect();
        tools.push(ABOUT_ME_TOOL_NAME.to_string());
        tools.sort();
        tools.dedup();
        let connectors: BTreeSet<String> = tools
            .iter()
            .filter_map(|t| t.strip_prefix("mcp__"))
            .filter_map(|t| t.split_once("__").map(|(server, _)| server.to_string()))
            .collect();
        let mock = env(trusty_code::task::mock_llm::MOCK_LLM_ENV);
        Self {
            assistant: home.id().as_str().to_string(),
            provider: provider_name(&turn.limits.model),
            turn,
            mock_llm: mock.is_some_and(|v| !v.is_empty()),
            tools,
            palace,
            connectors: connectors.into_iter().collect(),
        }
    }

    /// The reply for `only` (every section when `None`), at most
    /// [`MAX_ABOUT_ME_BYTES`].
    ///
    /// What: #12945 — cuts tool names from the end (`tools.truncated`), then
    /// connector names (`connectors.truncated`). Still over the cap, it
    /// returns [`over_cap_body`], a fixed reply with a top-level `truncated`
    /// object. Every cut drops whole JSON values, so the reply always parses
    /// and no string is split.
    /// Test: `super::tests::about_me_tests::the_reply_stays_under_the_cap_and_rejects_an_unknown_section`,
    /// `super::tests::about_me_tests::a_reply_over_the_cap_after_every_tool_cut_is_still_capped_and_marked`.
    fn render(&self, only: Option<Section>) -> String {
        let thread_id = AskTurn::current_thread_id();
        let fits = |tools: usize, connectors: usize| {
            let body = self
                .body(only, tools, connectors, thread_id.as_deref())
                .to_string();
            (body.len() <= MAX_ABOUT_ME_BYTES).then_some(body)
        };
        let all = self.connectors.len();
        for tools in (0..=self.tools.len()).rev() {
            if let Some(body) = fits(tools, all) {
                return body;
            }
        }
        for connectors in (0..all).rev() {
            if let Some(body) = fits(0, connectors) {
                return body;
            }
        }
        over_cap_body()
    }

    fn body(
        &self,
        only: Option<Section>,
        keep: usize,
        keep_connectors: usize,
        thread_id: Option<&str>,
    ) -> Value {
        let mock_llm = if self.mock_llm { "set" } else { "unset" };
        let mut out = Map::new();
        for section in Section::ALL {
            if only.is_some_and(|o| o != section) {
                continue;
            }
            let value = match section {
                Section::Model => json!({
                    "model": self.turn.limits.model,
                    "provider": self.provider,
                    "mock_llm": mock_llm,
                }),
                Section::Build => json!({
                    "version": build_info::VERSION,
                    "git_hash": build_info::GIT_HASH,
                    "dirty": build_info::is_dirty(),
                }),
                Section::Tools => self.tools_section(keep),
                Section::Palace => json!({
                    "own": self.palace,
                    "resolved": self.palace.is_some(),
                }),
                Section::Connectors => self.connectors_section(keep_connectors),
                Section::Limits => json!({
                    "max_turns": self.turn.limits.max_turns,
                    "timeout_secs": self.turn.limits.timeout_secs,
                    "max_replay_turns": self.turn.limits.max_replay_turns,
                    "max_replay_chars": self.turn.limits.max_replay_chars,
                    "max_completion_tokens": trusty_code::provider::DEFAULT_MAX_TOKENS,
                    "rate_limit": "none",
                }),
                Section::Turn => self.turn_section(thread_id),
            };
            out.insert(section.name().to_string(), value);
        }
        Value::Object(out)
    }

    /// The first `keep` tool names, grouped by class, and how many were cut.
    fn tools_section(&self, keep: usize) -> Value {
        let mut by_class: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for name in self.tools.iter().take(keep) {
            by_class
                .entry(class_of(name))
                .or_default()
                .push(name.as_str());
        }
        let mut section = json!({ "count": self.tools.len(), "by_class": by_class });
        if keep < self.tools.len() {
            section["truncated"] = json!(self.tools.len() - keep);
        }
        section
    }

    /// The first `keep` connector names, and how many were cut.
    fn connectors_section(&self, keep: usize) -> Value {
        let kept: Vec<&str> = self
            .connectors
            .iter()
            .take(keep)
            .map(String::as_str)
            .collect();
        let mut section = json!({ "mcp_servers": kept });
        if keep < self.connectors.len() {
            section["truncated"] = json!(self.connectors.len() - keep);
        }
        section
    }

    /// The turn section: the one reader of `client_surface`.
    /// Test: `super::tests::about_me_tests::origin_never_fills_the_client_surface_slot`.
    fn turn_section(&self, thread_id: Option<&str>) -> Value {
        // #12945 Dd3: display only; no gate, grant or scope reads this value.
        let (surface, source) = match self.turn.client_surface {
            Some(ClientSurface::Unknown) => ("unknown", "unrecognized"),
            Some(known) => (known.as_str(), "client_reported"),
            None => ("unknown", "absent"),
        };
        json!({
            "assistant": self.assistant,
            "thread_id": thread_id.unwrap_or("none"),
            "origin": origin_name(self.turn.origin),
            "request_kind": self.turn.kind.as_str(),
            "client_surface": surface,
            "client_surface_source": source,
            "client_surface_note": "client-reported; it grants no permission",
        })
    }
}

#[async_trait]
impl ToolExecutor for AboutMe {
    fn name(&self) -> &str {
        ABOUT_ME_TOOL_NAME
    }

    fn schema(&self) -> Value {
        let sections: Vec<&str> = Section::ALL.iter().map(|s| s.name()).collect();
        json!({
            "type": "function",
            "function": {
                "name": ABOUT_ME_TOOL_NAME,
                "description": "Read your own setup: model and provider, build, tools, \
                    memory palace, MCP connectors, limits, and this turn (assistant, thread, \
                    origin, request kind, client surface). Read-only. Call it instead of \
                    guessing.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "section": {
                            "type": "string",
                            "enum": sections,
                            "description": "One section; omit for all."
                        }
                    },
                    "additionalProperties": false
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        match requested(&args) {
            Ok(only) => ToolResult::ok(self.render(only)),
            Err(e) => ToolResult::err(e),
        }
    }
}

/// The section `args` asks for (`None`: all), or why `args` is refused.
fn requested(args: &Value) -> Result<Option<Section>, String> {
    let names = || {
        let names: Vec<&str> = Section::ALL.iter().map(|s| s.name()).collect();
        names.join(", ")
    };
    let map = match args {
        Value::Null => return Ok(None),
        Value::Object(map) => map,
        _ => return Err("about_me arguments must be an object".into()),
    };
    if map.keys().any(|k| k != "section") {
        return Err("about_me takes only `section`".into());
    }
    match map.get("section") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Section::ALL
            .iter()
            .copied()
            .find(|section| section.name() == s.as_str())
            .map(Some)
            .ok_or_else(|| format!("unknown section; use one of: {}", names())),
        Some(_) => Err(format!("`section` must be one of: {}", names())),
    }
}

/// The reply when even the cut sections exceed the cap: fixed text only, so
/// no input reaches it.
fn over_cap_body() -> String {
    let sections: Vec<&str> = Section::ALL.iter().map(|s| s.name()).collect();
    json!({
        "truncated": {
            "reason": "the reply is over the byte cap even with every tool and connector cut",
            "max_bytes": MAX_ABOUT_ME_BYTES,
            "hint": "ask for one section",
            "sections": sections,
        }
    })
    .to_string()
}

/// The class table: what a call to `name` can change; `None` when the table
/// does not name the tool.
///
/// Why: #12453 M24 F1 — the read-only cut must fail closed, so a read is a
/// tool this table names, never a tool it forgets.
/// What: the native non-reads, then the reads by name: the native reads, the
/// allowlisted MCP reads ([`is_read_only`]) and the skill catalog's native
/// tools ([`NATIVE_TOOLS`]). `web_search` is deliberately not named: its query
/// text leaves the machine (#12453 F2, ruling (a)).
/// Test: `super::tests::event_turn_tools_tests::an_unlisted_tool_is_cut_from_an_event_turn`,
/// `super::tests::event_turn_tools_tests::listed_mcp_and_skill_reads_survive_an_event_turn`.
fn listed_class(name: &str) -> Option<&'static str> {
    match name {
        PROPOSE_HANDOFF_TOOL_NAME => Some("proposes"),
        // #12797: reads only, but the owner's handoffs; a read-only turn never holds it.
        HANDOFF_STATUS_TOOL_NAME | ARCHITECT_REQUESTS_TOOL_NAME => Some("owner_read"),
        // #14492: sent at once, but only on the owner's own request in this turn.
        MESSAGE_ARCHITECT_TOOL_NAME => Some("sends_on_request"),
        SEND_EMAIL_TOOL_NAME => Some("sends_after_approval"),
        // #12974: the private invite copy writes only after the owner's yes.
        COPY_TOOL_NAME => Some("writes_after_approval"),
        CALENDAR_TOOL_NAME | TASKS_TOOL_NAME | SAVE_MARKDOWN_TOOL_NAME => Some("write"),
        // #13317: Google writes, each behind the approved-write wrapper.
        GMAIL_DRAFT_TOOL_NAME | DRIVE_CREATE_TOOL_NAME | WORKSPACE_EDIT_TOOL_NAME => Some("write"),
        // #12453 M47: own-palace memory, owner-channel turns only.
        MEMORY_REMEMBER_TOOL_NAME | MEMORY_FORGET_TOOL_NAME => Some("write"),
        // #13772: mail archive and label writes, wrapped and screened for eligibility.
        _ if MAIL_LABEL_TOOLS.contains(&name) => Some("write"),
        // #12453 F1: every read is named; the default below is deny.
        ABOUT_ME_TOOL_NAME
        | SERVICE_DIRECTORY_TOOL_NAME
        | OKG_SEARCH_TOOL_NAME
        | CONFLICTS_TOOL_NAME
        // #13773: free slots, read-only.
        | AVAILABILITY_TOOL_NAME
        // #13773: overlap and duration minutes; computes only, reads nothing.
        | TIME_OVERLAP_TOOL_NAME
        // #13783: the joined agenda, read-only.
        | AGENDA_TOOL_NAME
        | MEMORY_LIST_TOOL_NAME
        // #13437: the native task lists, read-only.
        | TASK_LISTS_TOOL_NAME => Some("read"),
        _ if is_read_only(name) || NATIVE_TOOLS.contains(&name) => Some("read"),
        _ => None,
    }
}

/// A tool's class as `about_me` prints it: an unlisted tool still prints as
/// `read`, as before #12453 F1; only [`is_read_class`] denies by default.
fn class_of(name: &str) -> &'static str {
    // #12453 F1: display unchanged; the deny default lives in `is_read_class`.
    listed_class(name).unwrap_or("read")
}

/// Whether the class table names `name` as a `write`: a tool whose
/// successful call saves or changes something in this turn.
///
/// Why: #13178 — the prompt's write-tools line and the not-saved guard need
/// one list of write tools, so it is this table's, never a second list.
/// Test: `super::tests::store_claims_tests::the_prompt_names_the_turns_write_tools_from_its_registry`.
pub(crate) fn is_write_class(name: &str) -> bool {
    listed_class(name) == Some("write")
}

/// Whether the class table names `name` as a tool whose successful call acts.
// #13230: an allowlist, so an unlisted tool or a `None`-class read backs no acknowledgement.
pub(crate) fn is_acting_class(name: &str) -> bool {
    matches!(
        listed_class(name),
        Some(
            "write"
                | "sends_after_approval"
                | "sends_on_request"
                | "writes_after_approval"
                | "proposes"
        )
    )
}

/// Whether the class table names `name` as a read.
///
/// Why: #12453 M24 — an event or unknown-origin turn keeps only these, so
/// the read-only set has one source and a new non-read class drops out of it.
/// F1: a tool the table does not name is not a read (deny by default).
/// Test: `super::tests::event_turn_tools_tests::the_read_only_set_is_derived_from_the_tool_class`,
/// `super::tests::event_turn_tools_tests::an_unlisted_tool_is_cut_from_an_event_turn`.
pub(crate) fn is_read_class(name: &str) -> bool {
    // #12453 F1: `None` (unlisted) is not a read.
    listed_class(name) == Some("read")
}

/// The provider name for `model`: `local` by prefix, else trusty-code's.
fn provider_name(model: &str) -> String {
    if model.starts_with("local/") || model.starts_with("ollama/") {
        return "local".to_string();
    }
    // #12453 M1.4: not OpenRouter; served at the instance's `[ask] base_url`.
    if super::lemonade::is_lemonade(model) {
        return "lemonade".to_string();
    }
    trusty_code::provider::provider_for(model)
        .name()
        .to_string()
}

/// The origin as on the wire; `none` when the request named none.
pub(super) fn origin_name(origin: Option<AskOrigin>) -> &'static str {
    match origin {
        None => "none",
        Some(AskOrigin::Cli) => "cli",
        Some(AskOrigin::Mcp) => "mcp",
        Some(AskOrigin::Plan) => "plan",
        // #12453: M24 event turns.
        Some(AskOrigin::Event) => "event",
        // #13140: a non-owner trusty-console ask.
        Some(AskOrigin::Chat) => "chat",
        // #12975: the console's verified owner.
        Some(AskOrigin::ChatOwner) => "chat_owner",
        // #12797: the plan runner's finished-handoff turn.
        Some(AskOrigin::HandoffFinished) => "handoff_finished",
        // #12800: a routine check.
        Some(AskOrigin::Check) => "check",
        Some(AskOrigin::Unknown) => "unknown",
    }
}

impl super::AskEngine {
    /// Record the client surface the transport reported for this engine's
    /// asks (#12945); display only, read by `about_me` alone.
    /// Test: `super::tests::about_me_tests::a_surface_changes_no_gate_decision_or_tool_list`.
    #[must_use]
    pub fn with_client_surface(mut self, surface: Option<ClientSurface>) -> Self {
        self.client_surface = surface;
        self
    }

    /// This ask's registry, built through the gate with this ask's facts.
    ///
    /// What: `build_registry_bound`'s registry over the engine's binding, else
    /// the home's own [`ConfigAccountBinding`], as `build_registry` does.
    /// #13633: its trusty-search reads are held to `mcp`'s spawn pin.
    /// #14751: a local-only ask's registry is cut by [`super::local_only::cut_tools`].
    /// #14169: a sandbox fixture replaces every executor ([`super::fixture_tools`]).
    /// Test: `super::tests::about_me_tests::about_me_reports_the_asks_model_and_turn`,
    /// `super::tests::local_only_tests::a_local_only_ask_is_answered_by_the_loopback_runtime`,
    /// `super::tests::fixture_tools_tests::an_ask_in_a_sandbox_answers_from_the_fixture`.
    pub(super) fn ask_tools(
        &self,
        mcp: &LoadedMcp,
        limits: &AskLimits,
        question: &str,
    ) -> AskTools {
        let binding: SharedBinding = match &self.account_binding {
            Some(binding) => Arc::clone(binding),
            None => Arc::new(ConfigAccountBinding::for_home(&self.home)),
        };
        let turn = AboutTurn {
            limits: limits.clone(),
            kind: self.kind,
            origin: self.origin,
            client_surface: self.client_surface,
            // #12453 F3: the thread's origin scopes the registry too.
            thread_origin: self.thread.as_ref().map(|t| t.origin),
            // #14492: decided from the home's setting and the owner's question.
            architect: self.architect_offer(question),
        };
        // #12832: `save_markdown` writes into this ask's own file store.
        // #13633: trusty-search held to the pin the set was spawned with.
        let pin = mcp.search_pin().map(str::to_string);
        let mut tools = build_registry_with(
            &self.home,
            mcp,
            binding,
            turn,
            &self.file_session(),
            true,
            pin,
        );
        // #14169: an offline replay refuses every tool; outside one, no change.
        super::replay::mock_if_replaying(&mut tools);
        // #14169: a sandbox rerun answers every tool from its verified fixture.
        super::fixture_tools::replace_if_fixture(&mut tools, &self.home.okg_dir());
        // #14751: a local-only ask is offered no tool that reaches the network.
        if limits.local_only {
            super::local_only::cut_tools(&mut tools);
        }
        tools
    }
}
