//! The ask engine: answer one question for one assistant instance (#11650).
//!
//! Why: slice 3a of the Trusty Assistants plan. An instance answers from its
//! own `instructions.md`, its own OKG and the read-only part of the MCP
//! catalog, and remembers earlier questions. It runs on trusty-code's
//! `AgentLoop` as a library; this module adds no loop of its own. Slice 3b
//! serves it per instance over a Unix socket (`daemon`).
//! What:
//! - [`ask`] — the production entry point: the real inference client and the
//!   operator's `servers.toml`.
//! - [`AskEngine`] — the same ask with the adapter and the MCP config path
//!   injectable; [`AskEngine::ask_with_cancel`] takes a per-ask cancel flag.
//! - [`SharedMcp`] — the MCP set one daemon starts once for all its asks
//!   (#12655).
//! - `artifact_claims` — no unbacked creation claim and no link offering an
//!   ingested source as an artifact (#12841).
//! - `cited_sources` — every file an answer cites must exist (#12831).
//! - `config` — the `[ask]` table ([`AskSettings`]).
//! - `coverage_totals` — no coverage total a source read in the ask does not
//!   state (#12881).
//! - `relayed_status` — a relayed task's status comes only from the source
//!   (#12881).
//! - `reply_drafts` — the suggested reply drafts in an answer, flagged by
//!   filter A, for the reply's `drafts` field (#13525).
//! - `tools` — the read-only registry ([`build_registry`]).
//! - `okg_search` — [`OkgSearchTool`].
//! - `mcp_scope` — the instance's `[mcp]` table over the global MCP servers
//!   (#12453).
//! - `source_lookup` — a request naming a document searches the OKG before
//!   the model, and its answer is settled against the result (#12841).
//! - `slack_read` — the seven `slack-mcp` read tools with direct messages kept
//!   out (#12453).
//! - `slack_channels` — the `[slack_read]` channel allowlist those reads are
//!   held to (#13538).
//! - `memory_read` — the trusty-memory reads, held to the instance's own
//!   palace (#12453 M42).
//! - `gw_scope` — the gworkspace read tools, run only as the bound account
//!   (#12453).
//! - `propose_handoff` — [`ProposeHandoffTool`], which only records a pending
//!   handoff proposal for `ta approve` (#12453).
//! - `mail` — [`SendEmailTool`], which shows a draft and sends it only after
//!   the owner replies `yes` to that draft in the same chat (#12453).
//! - `turn_log` — [`TurnLog`], the per-instance jsonl log replayed into each
//!   new transcript and appended only after an answer exists.
//! - `recall` — [`recall_block`], the turns older than the replay window that
//!   match the question, appended to the system message (#12453).
//! - `recall_concepts` — the concept groups that let recall match a
//!   paraphrase (#12453 M2).
//! - `ask_timing` — the `ask timing:` phase lines (#12453 M48).
//! - `state_block` — the saved goals, commitments and open delegations,
//!   appended to the system prompt when any are open (#12453).
//! - `error` — [`AskError`].
//! - `approval`, `owner_turns` — the write-approval gate and its one source,
//!   the owner's typed yes in the same thread; each ask turn runs its tools
//!   under [`owner_turns::in_turn`] with [`turn_for`] (#12453).
//! - `live_state` — tool-call logging, the engine read of a named task
//!   connector, and the answer check (#12830).
//! - `live_question` — which natural questions ask for the live task list;
//!   its doc holds the trigger table (#12850).
//! - `okg_docs`, `writing`, `handoff_claims` — document titles, the engine's
//!   title read, and the writing answer check: source path, no invented
//!   path, no "handed off" without a done record (#12832).
//! - `request_usage` — the per-request usage log, `TA_ASK_USAGE_LOG` (#12518).
//! - `replay` — [`replay::ReplayHarness`], an offline, side-effect-free
//!   replay of one recorded ask in a sandbox inside the home (#14169), on a
//!   model proven local only.
//! - `save_markdown` — [`SaveMarkdownTool`], the one write: markdown into the
//!   thread's own file store (#12832); #12795: into a project category, or a
//!   kept revision restored, only after the owner's yes.
//! - `turn_settle` — the thread ask, the files session, the pending-action
//!   block and the one save settlement of an answer (#12832).
//! - `threads` — [`ThreadStore`], origin-labelled threads, one file each
//!   (#12453 M23).
//! - `daemon` — the per-instance daemon and the `ta ask` client (#11650).
//!
//! Test: `tests` — the submodules under `ask/tests/`.

// #12945: the read-only `about_me` tool.
pub mod about_me;
pub mod approval;
// #13772: the shared archive-eligibility rule for archive and label proposals.
pub mod archive_eligibility;
// #13783: one agenda over calendar, due tasks and plan runs; reads only.
pub mod agenda;
pub mod agenda_tool;
// #14036: the agenda's time zone and the source it came from.
pub mod agenda_zone;
// #12841: no unbacked "I created" and no link into the OKG's `sources/`.
pub mod artifact_claims;
// #12453 M48: timing spans for cold-start measurement.
pub mod ask_timing;
// #14330: the files on a chat message: checks, and the request that carries them.
pub mod attachments_input;
mod attachments_llm;
mod attachments_notes;
mod attachments_writes;
mod file_claims;
// #13773: deterministic free slots with buffers; reads only.
pub mod availability;
// #13773: the free-slot read as a tool, registered with no `[grants]` row.
pub mod availability_tool;
pub mod bound_account;
pub mod calendar;
// #12831: a cited file that does not exist is not presented as a source.
pub mod cited_sources;
// #12800: the turn of a routine check; no tool, no engine read.
mod check_turn;
// #12800: how an answer proposes a routine check.
mod check_proposal;
mod code_command;
// #14492: messages to the Architect on the owner's request, and their state.
pub mod architect_messages;
pub mod config;
pub mod conflicts;
// #12881: a coverage total ("3 of 3 sources") stands only when a source states it.
pub mod coverage_totals;
// #11650: slice 3b, the per-instance daemon and the `ta ask` client.
pub mod daemon;
// #14745: an assistant's declared `[llm] aws_profile` / `aws_region`.
pub(crate) mod declared_aws;
pub mod error;
pub mod gw_backend;
// #12453: the gworkspace read tools, forced onto the bound account.
pub mod gw_scope;
// #12453 M1.4: `lemonade/` models answer through `[ask] base_url`.
pub mod lemonade;
// #12832: handoff claims checked against the approvals ledger.
pub mod handoff_claims;
// #14751: `[ask] local_only`, answered by a model on this machine only.
pub mod local_only;
// #12830: tool-call logging and the live-state answer check.
pub mod live_state;
// #12850: natural live-state task questions get the engine read too.
pub mod live_question;
// #12453: the approval-gated `send_email` tool.
pub mod mail;
// #12974: rescheduled-invite reads and the approval-gated private copy.
pub mod invite;
// #12453: per-instance `[mcp]` scope for the ask engine.
pub mod mcp_scope;
// #12832: query terms and document titles over the OKG.
pub mod okg_docs;
// #13620: documents come from the assistant's own trusty-search index.
pub mod okg_index;
pub mod okg_search;
// #12453: gated owner-event reschedule; unwired until the owner names the scope.
pub mod owner_event;
// #12453 control 5: one audit line per owner-origin propose and grant.
mod owner_audit;
// #12453: a typed yes in the same thread is the write-approval source.
pub mod owner_turns;
// #12453 M10: the approval-gated handoff tool.
pub mod propose_handoff;
pub mod recall;
// #12453: concept groups for paraphrase recall.
pub mod recall_concepts;
// #14169: offline replay of a recorded ask, for shadowing.
pub mod replay;
// #12453: goals, commitments and open delegations on every ask.
pub mod state_block;
// #12453 M42: trusty-memory reads held to the own palace.
pub mod memory_read;
// #13523: a recall keeps only own-palace hits.
pub(crate) mod own_hits;
// #12453 M47: own-palace memory writes on an owner-channel ask.
pub mod memory_write;
// #13600: a memory change the owner has read and said yes to.
mod memory_change;
// #13152: forget queued per turn; the owner is asked at its end.
mod memory_forget;
// #12881: a relayed task's status comes only from the source.
pub mod relayed_status;
// #13525: an answer's reply drafts and their review flags, display data only.
pub mod reply_drafts;
// #12518: per-request provider usage as JSON Lines.
pub mod request_usage;
// #12453 M24: the system prompt names only the turn's registered tools.
mod prompt;
// #14169: the sandbox-only fixed clock behind the date line.
pub mod prompt_clock;
// #14169: the sandbox-only tool layer that replays recorded results.
pub mod fixture_tools;
// #12832 crit 7: the read of a saved file, and the engine's reread of an edited article.
pub mod read_saved;
// #12832 crit 9: save claims naming an artifact rather than a file.
mod save_claims;
// #12832: the ask path's one write tool.
pub mod save_markdown;
// #13178: no save claim stands without a successful write call.
mod store_claims;
// #13309: no match or count claim stands without a successful read.
mod count_claims;
// #13309: a source request no call served gets one line.
mod source_calls;
mod source_tools;
// #12453: what a local Trusty service is, its live health, what this assistant may do.
mod service_directory;
// #12453: Slack read tools without direct messages.
pub mod slack_read;
// #13538: the per-instance `[slack_read]` channel allowlist.
pub mod slack_channels;
// #12921: split out of this file to keep it under the SLOC cap.
mod shared_mcp;
// #12981: assistant-owned skills, `<home>/skills/<name>/`.
pub mod skills;
// #12841: a request built on a named document searches the OKG first.
pub mod source_lookup;
// #12860: a source label naming no document is credited to the conversation.
pub mod source_labels;
// #13419: per-step timing of a thread ask; one line for a slow one.
mod step_timing;
pub mod tasks;
// #12453 M23: origin-labelled threads.
pub mod threads;
// #13773: overlap and duration minutes for typed times; pure, reads nothing.
pub mod time_overlap;
// #13322: outside tool results reach the model inside the untrusted fence.
pub mod tool_fence;
// #14169: model call text is removed from the answer.
pub mod tool_markup;
pub mod tools;
pub mod turn_log;
// #12832: split out to keep this file under the SLOC cap.
mod turn_settle;
// #14330: split out to keep this file under the SLOC cap.
mod turn_scope;
pub mod workspace_edit;
// #12921: `own_tasks` and `own_calendar` only where the instance grants them.
pub mod write_grants;
// #12832: the title read and the writing answer check.
pub mod writing;
// #12832 crit 10: the article and the teaser both saved in this thread.
mod writing_flow;
// #12453: read-only live web search, key by reference.
pub mod web_search;
// #12453: the web search provider over trusty-websearch (keyless, plus Brave).
pub mod web_search_internal;

// #12951: `pub(crate)` so the Runner's tests reuse the scripted adapter.
#[cfg(test)]
pub(crate) mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use trusty_code::agent_loop::{AgentLoop, AgentLoopConfig, AgentLoopError, CompactionConfig};
use trusty_code::llm::InferenceAdapter;
use trusty_code::provider::resolve_context_window;

use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

pub use about_me::{ABOUT_ME_TOOL_NAME, ClientSurface};
pub use config::{
    AskKind, AskLimits, AskSettings, DEFAULT_MAX_REPLAY_CHARS, DEFAULT_MAX_REPLAY_TURNS,
    DEFAULT_MAX_TURNS, DEFAULT_TIMEOUT_SECS,
};
pub use error::AskError;
pub use mail::{SEND_EMAIL_TOOL_NAME, SendEmailTool};
pub use okg_search::{OKG_SEARCH_TOOL_NAME, OkgSearchTool};
pub use owner_turns::AskOrigin;
use owner_turns::check_thread_key; // Moved for the SLOC cap.
pub use prompt::{
    current_time_line, profile_time_line, prompt_now, system_prompt, turn_prompt, turn_prompt_in,
}; // #12453 F3: thread-scoped prompt.
pub use propose_handoff::{PROPOSE_HANDOFF_TOOL_NAME, ProposeHandoffTool};
pub use recall::recall_block;
pub use reply_drafts::{AskOutcome, ReplyDraft}; // #13525: the reply's drafts.
pub use save_markdown::{FilesSession, SAVE_MARKDOWN_TOOL_NAME, SaveMarkdownTool};
use shared_mcp::McpSource; // #13773: moved for the SLOC cap.
pub use shared_mcp::SharedMcp;
pub use threads::{Origin, ThreadRef, ThreadStore};
pub use tools::{
    ASK_WRITE_TOOL, AskTools, Exclusion, READ_ONLY_MCP_TOOLS, build_registry, classify,
    serves_read_only_tools,
};
pub use turn_log::{LoadedLog, Recovery, TURN_LOG_FILE, TurnLog, TurnRecord, replay_window};
use turn_scope::project_root_of;
pub(crate) use turn_scope::turn_for;
use turn_settle::{assistant_rounds, final_message};
// #13178: `ask_log_line` moved beside `timeout_log_line` for the SLOC cap.
pub use turn_settle::{ask_log_line, timeout_log_line};
pub use web_search::{WEB_SEARCH_TOOL_NAME, WebSearchTool};

/// Answer `question` as the instance whose home is `home`, for a turn from
/// `origin`.
///
/// Why: the one-call form slice 3b's daemon wraps. #12975: a turn with no
/// origin is read-only, so the caller states where the ask came from.
/// What: builds the production client with
/// `trusty_code::task::mock_llm::build_llm_client` (no credential access at
/// construction) and runs [`AskEngine::ask`] with `origin` against the live
/// MCP config.
/// Test: `tests::engine_tests` drives the same path through [`AskEngine`]
/// with a scripted adapter.
pub async fn ask(
    home: &AssistantHome,
    question: &str,
    origin: AskOrigin,
) -> Result<String, AskError> {
    // #12975: an explicit origin; the engine's `None` default is read-only.
    AskEngine::production(home.clone())?
        .with_origin(Some(origin))
        .ask(question)
        .await
}

/// One instance's ask engine.
///
/// Why: the injectable form of [`ask`]; tests pass a scripted adapter and a
/// temp `servers.toml`. A long-lived engine serves many asks, so it holds no
/// cancel state of its own (#11650): each ask gets its own flag.
/// What: holds the home, the adapter and the MCP source. Construction touches
/// no filesystem and spawns nothing.
/// Test: `tests::engine_tests` — the whole module.
pub struct AskEngine {
    home: AssistantHome,
    llm: Arc<dyn InferenceAdapter>,
    mcp: McpSource,
    /// What each ask is for; picks the model (#12453).
    kind: AskKind,
    /// #12655: the MCP set, loaded once and shared with other engines.
    mcp_set: SharedMcp,
    /// #12453 M23: the thread this ask belongs to; `None` is a plain ask.
    thread: Option<ThreadRef>,
    /// #12453: the window-thread key of a plain ask; `None` is the instance
    /// thread.
    thread_key: Option<String>,
    reply_feedback: Vec<(String, bool)>,
    /// #12453 M23: how `begin` treats an `open` turn; only the daemon,
    /// holding its ask lock, sets [`threads::OpenTurns::RecoverOrphan`].
    open_turns: threads::OpenTurns,
    /// #12832 Dc4: the UI thread whose file store `save_markdown` writes to.
    files_session: Option<FilesSession>,
    /// #14330: the uploads of `files_session` this ask carries.
    attachments: Vec<attachments_input::AttachmentName>,
    /// #12453: the entry point the ask came through; `None` is no owner
    /// channel, so its turns can neither propose nor grant.
    origin: Option<AskOrigin>,
    /// #12945: the client-reported surface; display only, read by `about_me`.
    client_surface: Option<ClientSurface>,
    /// See #12453: the gworkspace binding; `None` is the home's `config.toml`.
    account_binding: Option<gw_scope::SharedBinding>,
    /// #12453 M1.4: route `lemonade/` asks to `[ask] base_url` (real client only).
    lemonade: bool,
    /// #14492: the way to the Architect; `None` is the real one.
    architect: Option<Arc<crate::handoff::architect_requests::ArchitectPort>>,
    /// #12518: the usage log path, so a per-ask adapter is logged too.
    usage_log: Option<PathBuf>,
}

impl AskEngine {
    /// An engine for `home` using `llm` and the operator's MCP config.
    pub fn new(home: AssistantHome, llm: Arc<dyn InferenceAdapter>) -> Self {
        Self {
            home,
            llm,
            mcp: McpSource::Live,
            kind: AskKind::Ask,
            mcp_set: SharedMcp::default(),
            thread: None,
            thread_key: None,
            reply_feedback: Vec::new(),
            open_turns: threads::OpenTurns::Refuse,
            files_session: None,
            attachments: Vec::new(),
            origin: None,
            client_surface: None,
            account_binding: None,
            lemonade: false,
            architect: None,
            usage_log: None,
        }
    }

    /// Bind this engine's gworkspace calls through `binding` (the test seam).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_account_binding(mut self, binding: gw_scope::SharedBinding) -> Self {
        self.account_binding = Some(binding);
        self
    }

    /// Use `shared` as this engine's MCP set, so engines built per ask by one
    /// daemon spawn each server once (#12655).
    /// Test: `tests::mcp_startup_tests::engines_sharing_the_set_spawn_each_server_once`.
    #[must_use]
    pub fn with_shared_mcp(mut self, shared: SharedMcp) -> Self {
        self.mcp_set = shared;
        self
    }

    /// Start this engine's MCP servers now, before any ask.
    ///
    /// Why: #12655 — the daemon pays the cold start before it reports ready,
    /// so its first ask lists every server's tools without waiting on them.
    /// What: fills the shared set as the first ask would. A `config.toml` that
    /// cannot be read, or an MCP scope that cannot be resolved (#12453 M39),
    /// is warned about and starts nothing; the ask then fails with that error.
    /// Test: `tests::mcp_startup_tests::engines_sharing_the_set_spawn_each_server_once`,
    /// `tests::connector_scope_tests::an_ask_after_a_failed_start_mcp_is_refused`.
    pub async fn start_mcp(&self) {
        let started = match self.project_root() {
            Ok(root) => self.mcp_tools(&root).await.map(drop),
            Err(e) => Err(e),
        };
        if let Err(e) = started {
            tracing::warn!(error = %e, "ask: MCP servers not started; the first ask reports why");
        }
    }

    /// An engine with the production inference client and MCP config.
    ///
    /// What: `trusty_code::task::mock_llm::build_llm_client_for_bedrock` on the
    /// assistant's declared `[llm] aws_region` / `aws_profile`
    /// (`declared_aws::production_client`, #14745), which
    /// touches no credential at construction, refuses an undefined declared
    /// profile when an `[ask]` model routes to Bedrock, and honours
    /// `TCODE_MOCK_LLM` for offline
    /// runs. #11650: the daemon builds one per ask. #12453 M1.4: the real
    /// client also routes `lemonade/` asks ([`lemonade`]); a mock wins.
    /// Test: `ask_starts_the_daemon_on_demand_and_it_exits_idle` (`tests/ask_daemon.rs`),
    /// `tests::lemonade_tests::production_routes_lemonade_unless_a_mock_is_set`.
    pub fn production(home: AssistantHome) -> Result<Self, AskError> {
        // #14745: the client carries the declared AWS profile and region.
        let llm = declared_aws::production_client(&home)?;
        Ok(Self::with_production_client(home, llm))
    }

    /// Load MCP servers from `servers_toml` instead of the operator's file.
    /// Test: `tests::tools_tests::the_registry_holds_no_coding_write_or_send_tool`.
    pub fn with_mcp_config(mut self, servers_toml: impl Into<PathBuf>) -> Self {
        self.mcp = McpSource::At(servers_toml.into());
        self
    }

    /// Log each LLM request's usage to `path` (`None`: no wrapper, unchanged).
    ///
    /// Why: #12518 — a study needs per-request cache-read tokens.
    /// Test: `tests::request_usage_tests::an_ask_with_a_usage_log_writes_one_line_per_request`.
    #[must_use]
    pub fn with_request_usage_log(mut self, path: Option<PathBuf>) -> Self {
        self.usage_log.clone_from(&path);
        self.llm = request_usage::wrap(self.llm, path);
        self
    }

    /// Run this engine's asks as `kind`; the default is [`AskKind::Ask`].
    /// Test: `tests::engine_tests::a_brief_is_sent_on_the_brief_model`.
    #[must_use]
    pub fn with_kind(mut self, kind: AskKind) -> Self {
        self.kind = kind;
        self
    }

    /// Run this engine's asks in `thread`; `None` (the default) is a plain ask.
    ///
    /// #12453 M23: outside the daemon there is no compare-and-swap on the
    /// thread file, so two library callers on one key can both run its turn;
    /// an `open` turn is refused there ([`AskError::ThreadBusy`]). Only the
    /// daemon, under its ask lock, recovers it ([`Self::under_ask_lock`]).
    /// Test: `tests::thread_tests::a_repeated_done_key_returns_the_stored_reply`.
    #[must_use]
    pub fn with_thread(mut self, thread: Option<ThreadRef>) -> Self {
        self.thread = thread;
        self
    }

    /// Run this engine's plain asks in window thread `key`; `None` (the
    /// default) is the instance's one plain-ask thread. Checked at ask time:
    /// a key that fails [`owner_turns::valid_thread_key`], or a key with a
    /// thread, is [`AskError::InvalidThreadKey`].
    /// Test: `tests::approval_tests::a_window_thread_key_is_validated`.
    #[must_use]
    pub fn with_thread_key(mut self, key: Option<String>) -> Self {
        self.thread_key = key;
        self
    }

    /// The entry point this engine's asks came through (#12453); `None`, the
    /// default, and any origin but [`AskOrigin::Cli`] and (#12975)
    /// [`AskOrigin::ChatOwner`] are not the owner's channel
    /// ([`AskOrigin::is_owner_channel`]): such a turn's tools can neither
    /// propose nor grant a write action. #12975: `None` also gets only the
    /// read-only tool set.
    /// Test: `daemon::tests::origin_tests::an_mcp_origin_yes_never_grants_a_pending_action`,
    /// `daemon::tests::origin_tests::a_cli_origin_yes_grants_the_pending_action`.
    #[must_use]
    pub fn with_origin(mut self, origin: Option<AskOrigin>) -> Self {
        self.origin = origin;
        self
    }

    // #12453 M23: crate-only, so no library caller can claim the lock.
    /// Mark this engine as running under the daemon's ask lock: an `open`
    /// thread turn is then an orphan, marked `failed` and re-run once.
    /// Test: `tests::thread_tests::a_crash_left_open_turn_is_recovered_once`.
    #[must_use]
    pub(crate) fn under_ask_lock(mut self) -> Self {
        self.open_turns = threads::OpenTurns::RecoverOrphan;
        self
    }

    /// Answer `question` with a fresh cancel flag nobody else holds.
    /// Test: `tests::engine_tests::a_cancel_does_not_reach_the_next_ask`.
    pub async fn ask(&self, question: &str) -> Result<String, AskError> {
        self.ask_with_cancel(question, Arc::new(AtomicBool::new(false)))
            .await
    }

    /// Answer `question`, then record the turn. Setting `cancel` stops the
    /// loop at the next turn boundary.
    ///
    /// Why: #11650 — the flag belongs to one ask. An engine-wide flag was never
    /// reset, so one cancel failed every later ask on a long-lived engine.
    ///
    /// What, in order: refuse a stopped instance ([`AskError::Stopped`],
    /// #12453) before anything else; refuse an empty question; refuse an
    /// unusable sandbox clock ([`AskError::SandboxClock`], #14169); read `instructions.md`
    /// ([`AskError::Instructions`]); read `config.toml` and resolve `[ask]`
    /// for this engine's [`AskKind`], logging [`ask_log_line`];
    /// load the turn log ([`TurnLog::load`]); read the saved state
    /// ([`state_block::for_home`], [`AskError::State`]); load MCP and build the read-only registry; replay
    /// the newest turns ([`replay_window`]) into a transcript under the system
    /// prompt, with the state block appended when one is open and [`recall_block`] over the older turns appended to the
    /// system prompt when any of them matches the question (#12453); run the
    /// loop with `cancel`. Only a non-empty final answer is returned and
    /// appended to the log. Every other outcome is an [`AskError`] and leaves
    /// the log unchanged. #12453 M23: with a thread set, [`Self::ask_thread`]
    /// runs instead of the turn-log steps. #13350: after the thread-key
    /// check, an owner's decline reply ([`crate::handoff::decline_reply`])
    /// is answered with no model call and no turn logged.
    /// Test: `tests::engine_tests::a_second_ask_sees_the_first_turn`,
    /// `tests::engine_tests::cancel_stops_at_the_next_turn_boundary`,
    /// `tests::engine_tests::a_cancel_does_not_reach_the_next_ask`,
    /// `tests::engine_tests::a_timeout_is_typed_and_leaves_the_log_alone`,
    /// `tests::engine_tests::an_instructions_error_stops_the_ask`,
    /// `tests::engine_tests::a_failed_ask_never_advances_the_log`,
    /// `tests::engine_tests::an_empty_model_is_sent_as_the_default`,
    /// `tests::engine_tests::a_brief_is_sent_on_the_brief_model`,
    /// `tests::engine_tests::a_fact_older_than_the_window_reaches_the_request_by_retrieval`,
    /// `tests::engine_tests::a_correction_is_recalled_after_the_original`,
    /// `tests::engine_tests::recall_never_crosses_into_another_home`,
    /// `tests::engine_tests::an_open_task_is_recalled_by_its_subject`,
    /// `tests::engine_tests::no_match_leaves_the_system_prompt_unchanged`,
    /// `tests::engine_tests::a_paraphrased_question_recalls_a_fact_from_thirty_turns_back`,
    /// `tests::engine_tests::a_paraphrased_correction_is_recalled_after_the_original`,
    /// `tests::engine_tests::a_newer_correction_in_the_replay_window_leaves_no_stale_current`,
    /// `tests::engine_tests::paraphrase_recall_never_crosses_into_another_home`,
    /// `tests::engine_tests::an_open_task_from_thirty_turns_back_is_recalled`,
    /// `tests::state_tests::a_stopped_engine_refuses_before_the_model`,
    /// `tests::state_tests::a_relay_only_engine_refuses_before_the_model`,
    /// `tests::decline_reply_tests::an_owner_decline_reply_declines_and_runs_no_model`,
    /// `tests::prompt_clock_tests::an_ask_with_an_unparsable_instant_is_refused`.
    pub async fn ask_with_cancel(
        &self,
        question: &str,
        cancel: Arc<AtomicBool>,
    ) -> Result<String, AskError> {
        Ok(self.ask_with_files(question, cancel).await?.0)
    }

    /// [`Self::ask_with_cancel`], with the names of the files this turn's
    /// `save_markdown` calls saved, in call order (#12832 Dc4), and #13525
    /// the answer's reply drafts ([`reply_drafts::for_answer`]). A repeated
    /// done thread key returns its stored reply and no files.
    /// Test: `daemon::tests::a_files_session_request_saves_into_that_store_and_returns_its_files`,
    /// `daemon::tests::a_reply_with_a_draft_carries_its_flagged_drafts_on_the_wire`.
    pub async fn ask_with_files(
        &self,
        question: &str,
        cancel: Arc<AtomicBool>,
    ) -> Result<AskOutcome, AskError> {
        // #12453: checked on every ask, so a daemon already running when the
        // instance was stopped refuses its next ask.
        // #13112: when the ask was received, before recall and the model call.
        let asked_at = chrono::Utc::now().to_rfc3339();
        // #14124: `architect` runs no model turn, `/code` included.
        if self.home.id().is_relay_only() {
            return Err(AskError::RelayOnly);
        }
        if let Some(reason) = crate::lifecycle::refusal(&self.home) {
            return Err(AskError::Stopped(reason));
        }
        let question = question.trim();
        if question.is_empty() {
            return Err(AskError::EmptyQuestion);
        }
        // #14169: a sandbox's unusable fixed clock refuses before any read.
        prompt_clock::now().map_err(AskError::SandboxClock)?;
        // #12453: checked before any read, so a bad key changes nothing.
        check_thread_key(self.thread_key.as_deref(), self.thread.is_some())?;
        // #13350, #13600: a typed decline, or a yes to a memory change; no model runs.
        if let Some(r) = self.answered_without_model(question, &asked_at).await {
            // #14330: no model ran, so no attached file was read.
            let files = !self.attachments.is_empty();
            return r.map(|answer| (attachments_input::unread(answer, files), vec![], vec![]));
        }
        let instructions = self
            .home
            .read_instructions()
            .map_err(AskError::Instructions)?;
        let config = read_home_config(&self.home).map_err(AskError::Config)?;
        let project_root = project_root_of(&self.home, config.as_ref());
        let limits = config
            .map(|c| c.ask)
            .unwrap_or_default()
            .resolve_for(&self.home.config_path(), self.kind)?;
        // #14330: every attached file is checked before anything else runs.
        let attached = self.load_attachments(&limits.model).await?;
        // #12453: one line per ask naming the model; never the question.
        tracing::info!("{}", ask_log_line(self.home.id(), self.kind, &limits.model));
        // #12453 M48: every timing phase is measured from the line above.
        let clock = ask_timing::AskClock::start(self.home.id());
        if let Some(thread) = &self.thread {
            // #12453 M23: a thread replays its own turns, never ask-turns.jsonl.
            // #13419: its steps are timed; a slow one logs its slowest step.
            return step_timing::recorded(self.ask_thread(
                thread,
                question,
                &instructions,
                &project_root,
                limits,
                cancel,
                &clock,
            ))
            .await;
        }
        // #12453: loaded (once per engine) before the prompt, which names an
        // MCP tool only when this set loaded it (M24).
        let loaded = self.loaded_mcp(&project_root, limits.local_only).await?; // #14751
        // #12453 M48: the turn-log load and recall are the pre-model memory read.
        clock.mark(ask_timing::PHASE_MEMORY_RECALL_START, "source=turn_log");
        let recall_started = clock.elapsed_ms();
        let log = TurnLog::for_home(&self.home);
        // #11650: `load` moves a corrupt last line aside (and warns) instead of
        // refusing every later ask; mid-file corruption is still an error.
        let mut turns = log.load()?.turns;
        // #14330: the files earlier turns had; without them the ask still runs.
        attachments_notes::fill(&log, &mut turns);
        // #12453: a keyed ask replays and recalls only its own thread's turns.
        if let Some(key) = self.thread_key.as_deref() {
            turns.retain(|t| t.thread_key.as_deref() == Some(key));
        }
        // #12453: the saved goals, commitments and open delegations.
        let state = state_block::for_home(&self.home)?;

        // #12453 M24: the prompt offers only what this origin's registry holds.
        // #13525: and this kind's; a digest names no send or handoff tool.
        let mut system = prompt::turn_prompt_for(
            &self.home,
            &instructions,
            self.origin,
            None,
            self.kind,
            &loaded,
        );
        if let Some(state) = &state {
            system.push_str("\n---\n");
            system.push_str(state);
        }
        // #12453: the model gets the date and time every turn, after the state
        // block and before recall. #13138: in the profile zone, else host-local.
        system.push('\n');
        system.push_str(&profile_time_line());
        // #11650: replay only the newest turns that fit the limits.
        let window = replay_window(&turns, limits.max_replay_turns, limits.max_replay_chars);
        self.apply_feedback(&mut system, window);
        // #12453: recall matching turns from before the window into the system
        // message, which compaction never shrinks; none match, nothing changes.
        // #12453 M2.1: its header says every replayed turn is newer than every
        // recalled entry, so a newer value in the window wins.
        if let Some(block) = recall_block(&turns[..turns.len() - window.len()], question) {
            system.push('\n');
            system.push_str(&block);
            system.push('\n');
        }
        // #12453 M48: recall done, with its own duration.
        let took = clock.elapsed_ms().saturating_sub(recall_started);
        clock.mark(
            ask_timing::PHASE_MEMORY_RECALL_DONE,
            &format!("source=turn_log took_ms={took}"),
        );
        if window.len() < turns.len() {
            tracing::debug!(
                instance = %self.home.id(),
                logged = turns.len(),
                replayed = window.len(),
                "ask: older turns left out of the replay window",
            );
        }
        // #12453: tools see this thread and the not-yet-logged question.
        let key = self.thread_key.as_deref();
        let ask_turn = turn_for(self.home.id(), None, key, question, self.origin);
        let pending_turn = ask_turn.clone();
        let run = self.run_turns(
            &system,
            window,
            question,
            &project_root,
            limits,
            cancel,
            &clock,
            attached.as_ref(),
        );
        let (answer, turn) = owner_turns::in_turn(ask_turn, run).await?;
        // #13419: the settle chain, moved out for the SLOC cap; each is a step.
        // #13309: a count the state block states needs no tool call.
        let state = state.as_deref().unwrap_or_default();
        let (answer, slack) = self
            .settle_plain(&answer, &turn, question, state, &instructions, pending_turn)
            .await?;
        // #14330: last, so an answer made without the model says so.
        let answer = attachments_input::settled(answer, attached.as_deref());
        let answer = attachments_writes::with_notice(answer, attached.as_deref());
        // #13309: a turn whose call failed or whose reply was qualified is not logged.
        let notes = attached.map_or_else(Vec::new, |a| a.notes.clone());
        let logged = self.log_plain_turn(&log, question, &answer, asked_at, &turn, slack, notes);
        step_timing::timed("log_plain_turn", logged).await?;
        // #13525: after every settle step, so the drafts are the reply's own text.
        Ok(turn_settle::answered(answer, &turn.calls))
    }

    /// Run the loop over `window` and `question` under `system`; the trimmed,
    /// non-empty answer and what the turn read, or the error. Writes no log.
    /// #12830: every tool is wrapped by [`live_state::logged`], so each call is
    /// logged and one line gives the turn's call count. A question naming an
    /// engine-read tool, or a natural live task question (#12850), gets
    /// [`live_state::read_named`] before the model runs;
    /// a named tool that is unavailable or fails ends the ask with a plain
    /// reply and no model request. #12832: a question naming a document title
    /// gets [`writing::read_titled`] too. #12841: a request naming a document
    /// gets [`source_lookup::read`], and its answer [`source_lookup::settle`].
    /// #12860: its answer gets [`source_labels::checked`] after the path check.
    /// #12881: then [`coverage_totals::checked`] and [`relayed_status::checked`].
    /// A loop timeout logs [`timeout_log_line`] (#12832). #12453 M48: the
    /// adapter is wrapped in [`ask_timing::wrap`], so each request logs its phases.
    /// Test: `tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`,
    /// `tests::ask_timing_tests::a_mocked_ask_logs_each_phase_in_order`,
    /// `tests::engine_tests::a_timed_out_ask_logs_one_line_with_rounds_and_calls`,
    /// `tests::coverage_totals_tests::an_invented_coverage_total_is_dropped_and_the_sources_named`,
    /// `tests::relayed_status_tests::h1_a_not_started_status_for_a_relayed_task_is_dropped_whole`,
    /// `tests::live_state_tests::the_engine_reads_a_named_tool_before_a_model_that_never_calls_it`,
    /// `tests::live_state_tests::an_unavailable_or_failing_connector_is_reported_plainly`,
    /// `tests::artifact_claims_tests::a_thread_ask_gets_the_same_check` (#12841).
    #[allow(clippy::too_many_arguments)] // #12453 M48: the ask clock.
    async fn run_turns(
        &self,
        system: &str,
        window: &[TurnRecord],
        question: &str,
        project_root: &Path,
        limits: AskLimits,
        cancel: Arc<AtomicBool>,
        clock: &Arc<ask_timing::AskClock>,
        attached: Option<&Arc<attachments_input::Attached>>,
    ) -> Result<(String, live_state::Turn), AskError> {
        // #12453: the home, not only its OKG, so `propose_handoff` is bound to it.
        // #12655: the set is loaded once per engine group, never per ask.
        // #12453 M39: an unresolvable MCP scope refuses the ask here.
        // #14751: the mode from this ask's one `config.toml` read, never a second.
        let mcp = self.mcp_tools_for(project_root, limits.local_only);
        let mcp = step_timing::timed("mcp_load", mcp).await?;
        // See #12453: every gworkspace call runs as the bound account.
        // #12945: through the gate, with this ask's facts for `about_me`.
        // #12832: `save_markdown` writes into this thread's own file store.
        let tools = self.ask_tools(&mcp, &limits, question);
        // #11650: a dead or broken MCP server must not be silent.
        // See #12453: moved into `AskTools::log` for the SLOC cap.
        tools.log(self.home.id());
        // #13178: the write tools named from the registry the model is given.
        let system = format!(
            "{system}\n{}",
            store_claims::write_tools_line(&tools.registry)
        );
        // #12832 crit 7: the record `save_markdown` already holds.
        let calls = tools.calls;
        // #13526: whether the turn offered a Slack tool, for the no-Slack line.
        let slack_offered = store_claims::slack_offered(&tools.registry);
        // #13322: fenced outside the call log, so recorded call text stays raw.
        let registry = tool_fence::fenced(live_state::logged_into(tools.registry, calls.clone()));
        // #14330: outermost, so a withheld write is no call of the turn.
        let registry = self.guard_writes(registry, question, attached);
        // See #12453: `/code`, `/code-status` and (#14110) a clock offset need no model.
        if let Some(done) =
            code_command::turn(self, question, window, &registry, &calls, slack_offered).await
        {
            return Ok(done);
        }
        let mut transcript = turn_log::replay(&system, window, question);
        // #12453 M1.4: a `lemonade/` model answers through its own address.
        let llm = self.llm_for(&limits)?;
        // #14330: the files go on the request only, never into the transcript.
        let llm = attachments_llm::wrap(llm, attached, question);
        // One ledger per assistant. A window key is the chat UI's thread ID.
        let thread = match &self.thread {
            Some(t) => threads::thread_id(t.origin, &t.key),
            None => self
                .thread_key
                .clone()
                .unwrap_or_else(|| self.file_session()),
        };
        let llm =
            request_usage::metered(llm, self.home.stores_dir().join("ask-usage.jsonl"), thread);
        // #12453 M48: each model request marks request_sent, first_byte, first_token.
        let llm = ask_timing::wrap(llm, Arc::clone(clock));
        let loop_config = AgentLoopConfig {
            max_turns: limits.max_turns,
            timeout_secs: limits.timeout_secs,
            // #11650: size compaction to the model's window, as trusty-code's
            // own loop sites do, not the test-only default.
            compaction: CompactionConfig::for_context_window(resolve_context_window(&limits.model)),
            model: limits.model,
            ..AgentLoopConfig::default()
        };
        // #12830: the engine reads a named connector itself, before the model.
        let bound = std::time::Duration::from_secs(loop_config.timeout_secs);
        let engine_read =
            match live_state::read_named(question, &registry, &mut transcript, bound).await {
                live_state::Read::NotNamed => None,
                live_state::Read::Done(tool) => Some(tool),
                live_state::Read::Unavailable => {
                    return Ok((live_state::unavailable_reply(), live_state::Turn::default()));
                }
                live_state::Read::Failed(tool) => {
                    let turn = live_state::Turn {
                        // #13309: named, so the turn log tells it from a model call.
                        engine_read: Some(tool.clone()),
                        calls: calls.snapshot(),
                        slack_offered,
                        file: None,
                    };
                    return Ok((live_state::failed_reply(&tool), turn));
                }
            };
        // #12832 crit 7: an article the author edited is reread before the model.
        // #12832 (F6): on a thread turn only; an unthreaded ask shares one session.
        if self.thread.is_some() || self.files_session.is_some() {
            let session = self.file_session();
            read_saved::reread_edited_article(
                &self.home,
                &session,
                &registry,
                &mut transcript,
                bound,
            )
            .await;
        }
        // #12832: a question naming a document title gets the engine's search.
        // #14319: a tie ends the ask with a question, if `reader` can answer it.
        let (home, reader) = (&self.home, self.reader());
        let read = writing::read_titled(question, home, &registry, &mut transcript, bound, reader);
        let titled = match read.await {
            writing::TitleRead::Tied(which) => return Ok((which, live_state::Turn::default())),
            writing::TitleRead::Searched(title) => Some(title),
            writing::TitleRead::None => None,
        };
        // #12841: a request built on a named document searches the OKG first.
        let lookup = source_lookup::read(
            question,
            titled.as_deref(),
            &calls.snapshot(),
            &registry,
            &mut transcript,
            bound,
        )
        .await;
        let agent = AgentLoop::new(loop_config, llm, Arc::new(registry))
            .with_cancel_flag(cancel)
            // #12453 M22: the same thread id an Architect handoff carries.
            .with_session_id(crate::handoff::architect::ask_thread_id(self.home.id()));
        // #12832 (Dc4 UAT at 553b75d7e3): a timed-out ask logs one line.
        let rounds_before = assistant_rounds(&transcript);
        // #13526: the answer is the run's last assistant text, not all of it.
        let text_mark = transcript.assistant_text_mark();
        let started = tokio::time::Instant::now();
        let run = agent.run_with_transcript(&mut transcript, question);
        let output = match step_timing::timed("model_loop", run).await {
            Ok(output) => output,
            Err(error) => {
                if matches!(error, AgentLoopError::Timeout { .. }) {
                    let rounds = assistant_rounds(&transcript).saturating_sub(rounds_before);
                    let line = timeout_log_line(
                        self.home.id(),
                        started.elapsed(),
                        rounds,
                        calls.snapshot().len(),
                    );
                    tracing::warn!("{line}");
                }
                return Err(error.into());
            }
        };
        let calls = calls.snapshot();
        // #12830: a run shows whether any tool was used, zero included.
        tracing::info!("ask: tool calls={}", calls.len());
        // #13419: the post-model checks, moved out for the SLOC cap; each is timed.
        let summary = output.summary.is_some();
        // #14169: call markup the model wrote as text never reaches the answer.
        let content = final_message(&transcript, text_mark, &output.content, summary);
        let content = tool_markup::stripped(content.trim());
        let answer = self
            .checked_answer(&content, question, window, &lookup, &calls, attached)
            .await?;
        let turn = live_state::Turn {
            engine_read,
            calls,
            slack_offered,
            file: attached.and_then(|a| a.read()),
        };
        Ok((answer, turn))
    }
}
