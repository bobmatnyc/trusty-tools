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
//! - `tools` — the read-only registry ([`build_registry`]).
//! - `okg_search` — [`OkgSearchTool`].
//! - `mcp_scope` — the instance's `[mcp]` table over the global MCP servers
//!   (#12453).
//! - `source_lookup` — a request naming a document searches the OKG before
//!   the model, and its answer is settled against the result (#12841).
//! - `slack_read` — the seven `slack-mcp` read tools with direct messages kept
//!   out (#12453).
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
//! - `error` — [`AskError`].
//! - `approval`, `owner_turns` — the write-approval gate and its one source,
//!   the owner's typed yes in the same thread; each ask turn runs its tools
//!   under [`owner_turns::in_turn`] with [`turn_for`] (#12453).
//! - `live_state` — tool-call logging, the engine read of a named task
//!   connector, and the answer check (#12830).
//! - `okg_docs`, `writing`, `handoff_claims` — document titles, the engine's
//!   title read, and the writing answer check: source path, no invented
//!   path, no "handed off" without a done record (#12832).
//! - `request_usage` — the per-request usage log, `TA_ASK_USAGE_LOG` (#12518).
//! - `threads` — [`ThreadStore`], origin-labelled threads, one file each
//!   (#12453 M23).
//! - `daemon` — the per-instance daemon and the `ta ask` client (#11650).
//!
//! Test: `tests` — the submodules under `ask/tests/`.

pub mod approval;
// #12841: no unbacked "I created" and no link into the OKG's `sources/`.
pub mod artifact_claims;
pub mod bound_account;
pub mod calendar;
// #12831: a cited file that does not exist is not presented as a source.
pub mod cited_sources;
pub mod config;
pub mod conflicts;
// #11650: slice 3b, the per-instance daemon and the `ta ask` client.
pub mod daemon;
pub mod error;
pub mod gw_backend;
// #12832: handoff claims checked against the approvals ledger.
pub mod handoff_claims;
// #12830: tool-call logging and the live-state answer check.
pub mod live_state;
// #12453: the approval-gated `send_email` tool.
pub mod mail;
// #12453: per-instance `[mcp]` scope for the ask engine.
pub mod mcp_scope;
// #12832: query terms and document titles over the OKG.
pub mod okg_docs;
pub mod okg_search;
// #12453: gated owner-event reschedule; unwired until the owner names the scope.
pub mod owner_event;
// #12453: a typed yes in the same thread is the write-approval source.
pub mod owner_turns;
// #12453 M10: the approval-gated handoff tool.
pub mod propose_handoff;
pub mod recall;
// #12453: concept groups for paraphrase recall.
pub mod recall_concepts;
// #12518: per-request provider usage as JSON Lines.
pub mod request_usage;
// #12453: Slack read tools without direct messages.
pub mod slack_read;
// #12841: a request built on a named document searches the OKG first.
pub mod source_lookup;
pub mod tasks;
// #12453 M23: origin-labelled threads.
pub mod threads;
pub mod tools;
pub mod turn_log;
pub mod workspace_edit;
// #12832: the title read and the writing answer check.
pub mod writing;
// #12453: read-only live web search, key by reference.
pub mod web_search;
// #12453: the web search provider over trusty-websearch (keyless, plus Brave).
pub mod web_search_internal;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use trusty_code::agent_loop::{AgentLoop, AgentLoopConfig, CompactionConfig, Transcript};
use trusty_code::llm::InferenceAdapter;
use trusty_code::mcp::McpToolSet;
use trusty_code::provider::resolve_context_window;

use crate::assistants::AssistantHome;
use crate::assistants::own_index_id;
use crate::assistants::project::read_home_config;
use crate::assistants::read_overrides;

pub use config::{
    AskKind, AskLimits, AskSettings, DEFAULT_MAX_REPLAY_CHARS, DEFAULT_MAX_REPLAY_TURNS,
    DEFAULT_MAX_TURNS, DEFAULT_TIMEOUT_SECS,
};
pub use error::AskError;
pub use mail::{SEND_EMAIL_TOOL_NAME, SendEmailTool};
pub use okg_search::{OKG_SEARCH_TOOL_NAME, OkgSearchTool};
pub use owner_turns::AskOrigin;
pub use propose_handoff::{PROPOSE_HANDOFF_TOOL_NAME, ProposeHandoffTool};
pub use recall::recall_block;
pub use threads::{Origin, ThreadRef, ThreadStore};
pub use tools::{
    AskTools, Exclusion, READ_ONLY_MCP_TOOLS, build_registry, classify, serves_read_only_tools,
};
pub use turn_log::{LoadedLog, Recovery, TURN_LOG_FILE, TurnLog, TurnRecord, replay_window};
pub use web_search::{WEB_SEARCH_TOOL_NAME, WebSearchTool};

/// Answer `question` as the instance whose home is `home`.
///
/// Why: the one-call form slice 3b's daemon wraps.
/// What: builds the production client with
/// `trusty_code::task::mock_llm::build_llm_client` (no credential access at
/// construction) and runs [`AskEngine::ask`] against the live MCP config.
/// Test: `tests::engine_tests` drives the same path through [`AskEngine`]
/// with a scripted adapter.
pub async fn ask(home: &AssistantHome, question: &str) -> Result<String, AskError> {
    AskEngine::production(home.clone())?.ask(question).await
}

/// The MCP tool set one daemon starts once and every ask of it reuses.
///
/// Why: #12655 — each ask spawned every MCP server again, so the first ask
/// waited for the slowest cold handshake (about 10 s for a cold
/// `trusty-search serve`), and a tool list that changed between asks broke
/// the prompt cache.
/// What: a cell filled by the first [`AskEngine::start_mcp`] or ask of any
/// engine holding a clone; later callers get the same set, and a caller that
/// arrives while it is starting waits for it. Each server keeps the full
/// handshake bound; none is dropped while it is still starting.
/// #12453: [`SharedMcp::reset`] swaps in an empty cell after a dropped ask,
/// so the next caller loads a fresh set and the old one, with its stdio
/// children, dies with its last holder.
/// Test: `tests::mcp_startup_tests::a_slow_server_is_in_every_request_and_spawned_once`,
/// `tests::mcp_startup_tests::engines_sharing_the_set_spawn_each_server_once`,
/// `daemon::tests::a_hang_up_mid_tool_call_replaces_the_shared_mcp_set`.
#[derive(Clone, Default)]
pub struct SharedMcp(Arc<std::sync::Mutex<Arc<McpCell>>>);

/// One load of the MCP set; [`SharedMcp`] holds the current one.
type McpCell = tokio::sync::OnceCell<Arc<McpToolSet>>;

impl std::fmt::Debug for SharedMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedMcp")
    }
}

impl SharedMcp {
    /// The current cell. A caller keeps it for its whole load, so a
    /// [`SharedMcp::reset`] meanwhile never hands it a half-filled cell.
    fn cell(&self) -> Arc<McpCell> {
        Arc::clone(&self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Forget the current set; the next caller loads a fresh one.
    ///
    /// Why: #12453 — an ask dropped mid tool call can leave a half-written
    /// frame in a stdio child's pipe, and the next request would follow it.
    /// What: swaps in an empty cell under the lock. The old set is dropped,
    /// killing its children (`kill_on_drop`), once its last holder lets go;
    /// a load already running on the old cell finishes there.
    /// Test: `daemon::tests::a_hang_up_mid_tool_call_replaces_the_shared_mcp_set`.
    pub fn reset(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Arc::default();
    }
}

/// Where the MCP server list comes from.
#[derive(Debug, Clone)]
enum McpSource {
    /// The operator's `servers.toml`; loads nothing under a test harness.
    Live,
    /// An explicit `servers.toml`, for tests.
    At(PathBuf),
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
    /// #12453 M23: how `begin` treats an `open` turn; only the daemon,
    /// holding its ask lock, sets [`threads::OpenTurns::RecoverOrphan`].
    open_turns: threads::OpenTurns,
    /// #12453: the entry point the ask came through; `None` is no owner
    /// channel, so its turns can neither propose nor grant.
    origin: Option<AskOrigin>,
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
            open_turns: threads::OpenTurns::Refuse,
            origin: None,
        }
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
    /// What: `trusty_code::task::mock_llm::build_llm_client`, which touches no
    /// credential at construction and honours `TCODE_MOCK_LLM` for offline
    /// runs. #11650: the daemon builds one per ask.
    /// Test: `ask_starts_the_daemon_on_demand_and_it_exits_idle` (`tests/ask_daemon.rs`).
    pub fn production(home: AssistantHome) -> Result<Self, AskError> {
        let llm = trusty_code::task::mock_llm::build_llm_client()
            .map_err(|e| AskError::Client(e.to_string()))?;
        Ok(Self::new(home, llm))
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
    /// default, and any origin but [`AskOrigin::Cli`] are not the owner's
    /// channel ([`AskOrigin::is_owner_channel`]): such a turn's tools can
    /// neither propose nor grant a write action.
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
    /// What, in order: refuse an empty question; read `instructions.md`
    /// ([`AskError::Instructions`]); read `config.toml` and resolve `[ask]`
    /// for this engine's [`AskKind`], logging [`ask_log_line`];
    /// load the turn log ([`TurnLog::load`]); load MCP and build the read-only registry; replay
    /// the newest turns ([`replay_window`]) into a transcript under the system
    /// prompt, with [`recall_block`] over the older turns appended to the
    /// system prompt when any of them matches the question (#12453); run the
    /// loop with `cancel`. Only a non-empty final answer is returned and
    /// appended to the log. Every other outcome is an [`AskError`] and leaves
    /// the log unchanged. #12453 M23: with a thread set, [`Self::ask_thread`]
    /// runs instead of the turn-log steps.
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
    /// `tests::engine_tests::an_open_task_from_thirty_turns_back_is_recalled`.
    pub async fn ask_with_cancel(
        &self,
        question: &str,
        cancel: Arc<AtomicBool>,
    ) -> Result<String, AskError> {
        let question = question.trim();
        if question.is_empty() {
            return Err(AskError::EmptyQuestion);
        }
        // #12453: checked before any read, so a bad key changes nothing.
        check_thread_key(self.thread_key.as_deref(), self.thread.is_some())?;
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
        // #12453: one line per ask naming the model; never the question.
        tracing::info!("{}", ask_log_line(self.home.id(), self.kind, &limits.model));
        if let Some(thread) = &self.thread {
            // #12453 M23: a thread replays its own turns, never ask-turns.jsonl.
            return self
                .ask_thread(
                    thread,
                    question,
                    &instructions,
                    &project_root,
                    limits,
                    cancel,
                )
                .await;
        }
        let log = TurnLog::for_home(&self.home);
        // #11650: `load` moves a corrupt last line aside (and warns) instead of
        // refusing every later ask; mid-file corruption is still an error.
        let turns = log.load()?.turns;

        let mut system = system_prompt(&self.home, &instructions);
        // #11650: replay only the newest turns that fit the limits.
        let window = replay_window(&turns, limits.max_replay_turns, limits.max_replay_chars);
        // #12453: recall matching turns from before the window into the system
        // message, which compaction never shrinks; none match, nothing changes.
        // #12453 M2.1: its header says every replayed turn is newer than every
        // recalled entry, so a newer value in the window wins.
        if let Some(block) = recall_block(&turns[..turns.len() - window.len()], question) {
            system.push('\n');
            system.push_str(&block);
            system.push('\n');
        }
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
        let run = self.run_turns(&system, window, question, &project_root, limits, cancel);
        let (answer, turn) = owner_turns::in_turn(ask_turn, run).await?;
        // #12830: settle the answer against what this turn actually read.
        let answer = live_state::guard_answer(&answer, &turn, question, &instructions);
        // #12832: the found document and the approvals ledger settle it too.
        let answer = writing::settle(&answer, question, &turn.calls, &self.home).await;
        // #12841: the final answer: no unbacked claim, no source file as artifact.
        let answer = artifact_claims::checked(&answer, &self.home, &turn.calls).into_owned();
        let answer = self.with_pending_action(answer, pending_turn).await?;
        log.append(&TurnRecord::now(question, &answer).with_thread_key(self.thread_key.clone()))?;
        Ok(answer)
    }

    /// Answer `question` in `thread`, settling its turn `done` or `failed`.
    ///
    /// Why: #12453 M23 — an Architect decision lands in its own thread, and a
    /// repeated key never makes a second thread or a second answer (ruling B).
    /// What: [`ThreadStore::begin`] returns a stored reply for a done key,
    /// refuses other text for the key, refuses an open turn (or, under the
    /// daemon lock, records it orphaned and re-runs it once), or opens the
    /// turn. The thread's earlier done turns
    /// are replayed under the system prompt plus
    /// [`threads::instruction_block`]; no recall, no ask-turns.jsonl. An
    /// answer settles the turn `done`; any error settles it `failed` and is
    /// returned, so a failed turn never reads as answered.
    /// Test: `tests::thread_tests::a_provider_error_ends_the_turn_failed_never_done`,
    /// `tests::thread_tests::an_architect_turn_carries_the_instruction_block`,
    /// `tests::thread_tests::a_failed_turn_is_rerun_on_the_same_file`,
    /// `tests::thread_tests::a_lost_failed_write_is_recovered_as_an_orphan`.
    async fn ask_thread(
        &self,
        thread: &ThreadRef,
        question: &str,
        instructions: &str,
        project_root: &Path,
        limits: AskLimits,
        cancel: Arc<AtomicBool>,
    ) -> Result<String, AskError> {
        let store = ThreadStore::for_home(&self.home);
        let open = match store.begin(thread, question, self.open_turns)? {
            threads::Begin::Answered(reply) => return Ok(reply),
            threads::Begin::Run(open) => open,
        };
        let history = open.history();
        let window = replay_window(&history, limits.max_replay_turns, limits.max_replay_chars);
        let mut system = system_prompt(&self.home, instructions);
        system.push_str(&threads::instruction_block(thread.origin));
        let text = open.text().to_string();
        // #12453: the open turn is already in the thread file.
        let ask_turn = turn_for(self.home.id(), Some(thread), None, &text, self.origin);
        let pending_turn = ask_turn.clone();
        let run = self.run_turns(&system, window, &text, project_root, limits, cancel);
        let settled = match owner_turns::in_turn(ask_turn, run).await {
            Ok((answer, turn)) => {
                // #12830: as in a plain ask.
                let answer = live_state::guard_answer(&answer, &turn, &text, instructions);
                // #12832: as in a plain ask.
                let answer = writing::settle(&answer, &text, &turn.calls, &self.home).await;
                // #12841: as in a plain ask.
                let answer =
                    artifact_claims::checked(&answer, &self.home, &turn.calls).into_owned();
                // See #12453: an unread pending action fails the turn.
                self.with_pending_action(answer, pending_turn).await
            }
            Err(e) => Err(e),
        };
        match settled {
            Ok(answer) => {
                open.done(&answer)?;
                Ok(answer)
            }
            Err(e) => {
                if let Err(write) = open.failed(&e.to_string()) {
                    tracing::error!(error = %write, "ask: failed thread turn not recorded");
                }
                Err(e)
            }
        }
    }

    /// Run the loop over `window` and `question` under `system`; the trimmed,
    /// non-empty answer and what the turn read, or the error. Writes no log.
    /// #12830: every tool is wrapped by [`live_state::logged`], so each call is
    /// logged and one line gives the turn's call count. A question naming an
    /// engine-read tool gets [`live_state::read_named`] before the model runs;
    /// a named tool that is unavailable or fails ends the ask with a plain
    /// reply and no model request. #12832: a question naming a document title
    /// gets [`writing::read_titled`] too. #12841: a request naming a document
    /// gets [`source_lookup::read`], and its answer [`source_lookup::settle`].
    /// Test: `tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`,
    /// `tests::live_state_tests::the_engine_reads_a_named_tool_before_a_model_that_never_calls_it`,
    /// `tests::live_state_tests::an_unavailable_or_failing_connector_is_reported_plainly`,
    /// `tests::artifact_claims_tests::a_thread_ask_gets_the_same_check` (#12841).
    async fn run_turns(
        &self,
        system: &str,
        window: &[TurnRecord],
        question: &str,
        project_root: &Path,
        limits: AskLimits,
        cancel: Arc<AtomicBool>,
    ) -> Result<(String, live_state::Turn), AskError> {
        // #12453: the home, not only its OKG, so `propose_handoff` is bound to it.
        // #12655: the set is loaded once per engine group, never per ask.
        // #12453 M39: an unresolvable MCP scope refuses the ask here.
        let mcp = self.mcp_tools(project_root).await?;
        let tools = build_registry(&self.home, &mcp);
        // #11650: a dead or broken MCP server must not be silent.
        tools.diagnostics.log();
        if !tools.excluded.is_empty() {
            tracing::debug!(
                instance = %self.home.id(),
                excluded = tools.excluded.len(),
                "ask: MCP tools off the read-only allowlist were not registered",
            );
        }
        let mut transcript = replay(system, window, question);
        let loop_config = AgentLoopConfig {
            max_turns: limits.max_turns,
            timeout_secs: limits.timeout_secs,
            // #11650: size compaction to the model's window, as trusty-code's
            // own loop sites do, not the test-only default.
            compaction: CompactionConfig::for_context_window(resolve_context_window(&limits.model)),
            model: limits.model,
            ..AgentLoopConfig::default()
        };
        let (registry, calls) = live_state::logged(tools.registry);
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
                        engine_read: None,
                        calls: calls.snapshot(),
                    };
                    return Ok((live_state::failed_reply(&tool), turn));
                }
            };
        // #12832: a question naming a document title gets the engine's search.
        let titled =
            writing::read_titled(question, &self.home, &registry, &mut transcript, bound).await;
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
        let agent = AgentLoop::new(loop_config, Arc::clone(&self.llm), Arc::new(registry))
            .with_cancel_flag(cancel)
            // #12453 M22: the same thread id an Architect handoff carries.
            .with_session_id(crate::handoff::architect::ask_thread_id(self.home.id()));
        let output = agent.run_with_transcript(&mut transcript, question).await?;
        let calls = calls.snapshot();
        // #12830: a run shows whether any tool was used, zero included.
        tracing::info!("ask: tool calls={}", calls.len());

        // #12831: a cited file this ask could not read is not a source.
        let answer = cited_sources::checked(output.content.trim(), &self.home, question, &calls);
        if answer.is_empty() {
            return Err(AskError::EmptyAnswer);
        }
        // #12841: an answer ignoring the looked-up source never stands as built on it.
        let answer = source_lookup::settle(&answer, &lookup, question, &calls);
        let turn = live_state::Turn { engine_read, calls };
        Ok((answer.to_string(), turn))
    }

    /// `answer`, then the engine's block for the action proposed in `turn`.
    ///
    /// Why: the owner approves what the store holds, so the engine shows it;
    /// the model's retelling may differ (an injected email can steer it).
    /// What: [`approval::pending_in_turn`] on a blocking task; an action found
    /// is appended as [`approval::pending_block`] after every answer check,
    /// so no check or model text edits it. Only the newest proposal is open,
    /// so only it is shown. A failed read is [`AskError::PendingAction`]: the
    /// caller logs no question, so no later yes can match the anchor.
    /// Test: `tests::mail_tests::the_answer_shows_the_stored_pending_action_whatever_the_model_says`,
    /// `tests::mail_tests::an_unreadable_pending_action_fails_the_ask_and_logs_nothing`.
    async fn with_pending_action(
        &self,
        answer: String,
        turn: owner_turns::AskTurn,
    ) -> Result<String, AskError> {
        // See #12453: fail closed; the owner never approves an unseen action.
        let home = self.home.path().to_path_buf();
        let instance = self.home.id().as_str().to_string();
        let found =
            tokio::task::spawn_blocking(move || approval::pending_in_turn(&home, &instance, &turn))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
        match found {
            Ok(None) => Ok(answer),
            Ok(Some(action)) => Ok(format!("{answer}\n\n{}", approval::pending_block(&action))),
            Err(e) => {
                tracing::warn!(error = %e, "ask: the pending action could not be read");
                Err(AskError::PendingAction(e))
            }
        }
    }

    /// The project root `config.toml` names, read for [`AskEngine::start_mcp`].
    fn project_root(&self) -> Result<PathBuf, AskError> {
        let config = read_home_config(&self.home).map_err(AskError::Config)?;
        Ok(project_root_of(&self.home, config.as_ref()))
    }

    /// The shared MCP set, loaded by [`AskEngine::load_mcp`] on first use.
    ///
    /// What: #12655 — the first caller loads; a caller arriving meanwhile
    /// waits for that load. The instance's `[mcp]` table and project root are
    /// read at that load, so a change to either reaches the next daemon.
    /// #12453 M39: a failed load leaves the cell empty, so the next ask retries.
    async fn mcp_tools(&self, project_root: &Path) -> Result<Arc<McpToolSet>, AskError> {
        // #12453: the cell is taken once, so a reset cannot swap it mid-load.
        let cell = self.mcp_set.cell();
        let set = cell
            .get_or_try_init(|| async { self.load_mcp(project_root).await.map(Arc::new) })
            .await?;
        Ok(Arc::clone(set))
    }

    /// Load the MCP tool set from this engine's source.
    ///
    /// What: #11650 — spawns only the servers with at least one allowlisted
    /// tool ([`serves_read_only_tools`]); the others are never started.
    /// #12453 — honours the instance's `[mcp]` table through
    /// [`mcp_scope::scoped_servers`], and spawns an instance-scoped server
    /// (`slack-mcp`) only when that table lists it ([`mcp_scope::ask_wants`]).
    /// #12453 M39 (fail closed): with a table, a malformed table, no shared
    /// file path, a global file that does not parse, or a scoped file that
    /// cannot be written is [`AskError::McpScope`]; the ask never falls back
    /// to the global servers and never runs with none. Every server gets the
    /// full handshake bound (#12655); callers go through
    /// [`AskEngine::mcp_tools`].
    /// Test: `tests::engine_tests::only_servers_with_allowlisted_tools_are_spawned`,
    /// `tests::mcp_scope_tests::another_instance_gets_no_slack_tool`,
    /// `tests::mcp_startup_tests::a_slow_server_is_in_every_request_and_spawned_once`,
    /// `tests::connector_scope_tests::an_unresolvable_scope_refuses_the_ask`,
    /// `tests::connector_scope_tests::a_malformed_mcp_table_refuses_the_mcp_load`,
    /// `tests::connector_scope_tests::a_refusal_never_echoes_the_servers_file`.
    async fn load_mcp(&self, project_root: &Path) -> Result<McpToolSet, AskError> {
        let read = read_overrides(&self.home);
        if read.error.is_some() {
            // #12453 M39: was a warning and the global servers. The detail is
            // left out: a schema error's first line can quote a value.
            return Err(AskError::McpScope(format!(
                "the `[mcp]` table in `{}` does not parse or does not match its schema",
                read.path.display()
            )));
        }
        let overrides = read.overrides;
        let wanted = |server: &str| mcp_scope::ask_wants(server, &overrides);
        let global = match &self.mcp {
            McpSource::Live if overrides.is_empty() => {
                return Ok(McpToolSet::load_only(project_root, &wanted).await);
            }
            // #12453: as `load_only`, never the operator's file under a test.
            McpSource::Live if trusty_common::running_under_test_harness() => {
                return Ok(McpToolSet::default());
            }
            McpSource::Live => crate::mcp::shared::shared_path().map_err(|e| {
                AskError::McpScope(format!("no shared MCP server file path resolves: {e}"))
            })?,
            McpSource::At(path) => path.clone(),
        };
        let scoped = mcp_scope::scoped_servers(&global, &overrides).map_err(AskError::McpScope)?;
        Ok(McpToolSet::load_at_only(scoped.path(), project_root, &wanted).await)
    }
}

/// The chat turn an ask's tools run in (#12453).
///
/// What: a plain ask is [`owner_turns::plain_thread_id`] of its window key
/// with `question` as the owner's current message, which `ask-turns.jsonl`
/// holds only after the answer. A thread ask is its `thr_<16 hex>` id with no
/// extra message: the open turn is already in the thread file. The only maker
/// of an engine turn, the one kind the gate accepts. An `origin` that is not
/// an owner channel ([`AskOrigin::is_owner_channel`]) marks the turn
/// [`owner_turns::AskTurn::off_owner_channel`], which the gate refuses.
/// Test: `approval::tests::the_engine_turn_reaches_a_tool_and_falls_back_outside_it`,
/// `approval::tests::a_turn_off_the_owner_channel_can_neither_propose_nor_grant`.
pub(crate) fn turn_for(
    instance: &crate::assistants::AssistantInstanceId,
    thread: Option<&ThreadRef>,
    key: Option<&str>,
    question: &str,
    origin: Option<AskOrigin>,
) -> owner_turns::AskTurn {
    let turn = match thread {
        Some(t) => owner_turns::AskTurn::engine(threads::thread_id(t.origin, &t.key), None),
        None => owner_turns::AskTurn::engine(
            owner_turns::plain_thread_id(instance, key),
            Some(question.to_string()),
        ),
    };
    // #12453: an ask from the MCP surface, the console or an older client is not the owner's.
    if AskOrigin::is_owner_channel(origin) {
        turn
    } else {
        turn.off_owner_channel()
    }
}

/// Refuse a window-thread key that is malformed or sent with a thread.
/// Test: `approval::tests::a_window_thread_key_is_validated`.
fn check_thread_key(key: Option<&str>, threaded: bool) -> Result<(), AskError> {
    match key {
        None => Ok(()),
        Some(_) if threaded => Err(AskError::InvalidThreadKey(
            "a thread ask takes no window-thread key".into(),
        )),
        Some(k) if owner_turns::valid_thread_key(k) => Ok(()),
        Some(_) => Err(AskError::InvalidThreadKey(format!(
            "it must be 1 to {} ASCII letters, digits, `_` or `-`",
            owner_turns::MAX_THREAD_KEY_LEN
        ))),
    }
}

/// The project root for MCP resolution: `config.toml`'s `project_dir`, else
/// the home itself.
fn project_root_of(
    home: &AssistantHome,
    config: Option<&crate::assistants::AssistantHomeConfig>,
) -> PathBuf {
    config
        .and_then(|c| c.project_dir.clone())
        .unwrap_or_else(|| home.path().to_path_buf())
}

/// The info line one ask logs: instance, kind and resolved model (#12453).
/// It carries no question text and no credential.
/// Test: `tests::engine_tests::the_ask_log_line_names_instance_kind_and_model`.
pub fn ask_log_line(
    instance: &crate::assistants::AssistantInstanceId,
    kind: AskKind,
    model: &str,
) -> String {
    format!("ask: instance={instance} kind={kind} model={model}")
}

/// The system prompt: the instance's instructions, then a note naming its
/// primary OKG and the read-only tool scope. #12453 M22: it steers coding
/// requests to the Architect. #12832: the reply says the request is proposed
/// and awaiting approval, with the approve command, never "handed off".
/// #12830: it says replayed turns are not live state and a live-state answer
/// needs a tool call in this turn. #12841: it asks for a requested outline
/// inline, with a plain statement that it cannot be saved. #12453: email
/// drafts are shown first and sent only after the owner's typed yes.
/// Test: `tests::engine_tests::a_second_ask_sees_the_first_turn`,
/// `tests::artifact_claims_tests::the_system_prompt_asks_for_the_outline_inline`,
/// `tests::tools_tests::the_system_prompt_says_a_handoff_is_not_doing_the_work`,
/// `tests::mail_tests::the_system_prompt_says_drafts_wait_for_a_typed_yes`.
pub fn system_prompt(home: &AssistantHome, instructions: &str) -> String {
    let id = home.id();
    format!(
        "{instructions}\n\n---\n\
         Primary OKG: your knowledge graph is the store `okg://{id}` at `{okg}` \
         (search index `{index}`). Search it with the `{OKG_SEARCH_TOOL_NAME}` tool.\n\
         Apart from `{SEND_EMAIL_TOOL_NAME}`, your tools are read-only: you cannot run commands, \
         change files or send messages.\n\
         For a simple lookup of public facts, you may call `{WEB_SEARCH_TOOL_NAME}` and cite the \
         URLs it returns.\n\
         Email drafts are shown first and sent only after the owner replies `yes` to them in this \
         chat: `{SEND_EMAIL_TOOL_NAME}` without an approval id only records the draft; show it to \
         the user exactly, with its approval id and the reply step it returns. When the owner's \
         next message is that yes, call `{SEND_EMAIL_TOOL_NAME}` again with the same draft and the \
         approval id. Never say it was sent until a call with the approval id returns status \
         `sent`.\n\
         To suggest coding work, call `{PROPOSE_HANDOFF_TOOL_NAME}` with target `architect`; the \
         Architect routes it to trusty-code or a PM. The call only records a proposal the owner \
         reviews and approves with `ta approve … --yes`; you never hand work off yourself. After \
         the call, tell the user the request is proposed and awaiting their approval, give the \
         `approve_command` it returned, and say you did not do the work yourself. Never say it \
         was handed off.\n\
         Earlier turns are a record of what was said then, not current state. To report anything \
         a tool reads (tasks, messages, files, calendars), call that tool in this turn and quote \
         only what it returns; if you cannot call it, say you cannot read live state.\n\
         You cannot create, save or edit canvases, documents or files. Asked for one, give its \
         content (for example an outline) inline in your reply and say you cannot save it. Never \
         link a file under the OKG's `sources/` as the result: those are read-only ingested copies.\n",
        instructions = instructions.trim_end(),
        okg = home.okg_dir().display(),
        index = own_index_id(id),
    )
}

/// A transcript holding `turns` (the replay window), then `question` as the
/// new user turn.
/// Test: `tests::engine_tests::a_second_ask_sees_the_first_turn`.
fn replay(system: &str, turns: &[TurnRecord], question: &str) -> Transcript {
    let Some((first, rest)) = turns.split_first() else {
        return Transcript::seed(system, question);
    };
    let mut transcript = Transcript::seed(system, &first.question);
    transcript.push_assistant(Some(first.answer.clone()), &[]);
    for turn in rest {
        transcript.push_user(&turn.question);
        transcript.push_assistant(Some(turn.answer.clone()), &[]);
    }
    transcript.push_user(question);
    transcript
}
