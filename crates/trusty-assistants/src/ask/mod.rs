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
//! - `cited_sources` — every file an answer cites must exist (#12831).
//! - `config` — the `[ask]` table ([`AskSettings`]).
//! - `tools` — the read-only registry ([`build_registry`]).
//! - `okg_search` — [`OkgSearchTool`].
//! - `mcp_scope` — the instance's `[mcp]` table over the global MCP servers
//!   (#12453).
//! - `slack_read` — the seven `slack-mcp` read tools with direct messages kept
//!   out (#12453).
//! - `propose_handoff` — [`ProposeHandoffTool`], which only records a pending
//!   handoff proposal for `ta approve` (#12453).
//! - `turn_log` — [`TurnLog`], the per-instance jsonl log replayed into each
//!   new transcript and appended only after an answer exists.
//! - `recall` — [`recall_block`], the turns older than the replay window that
//!   match the question, appended to the system message (#12453).
//! - `recall_concepts` — the concept groups that let recall match a
//!   paraphrase (#12453 M2).
//! - `error` — [`AskError`].
//! - `live_state` — tool-call logging, the engine read of a named task
//!   connector, and the answer check (#12830).
//! - `okg_docs`, `writing`, `handoff_claims` — document titles, the engine's
//!   title read, and the writing answer check: source path, no invented
//!   path, no "handed off" without a done record (#12832).
//! - `request_usage` — the per-request usage log, `TA_ASK_USAGE_LOG` (#12518).
//! - `save_markdown` — [`SaveMarkdownTool`], the one write: markdown into the
//!   thread's own file store (#12832).
//! - `threads` — [`ThreadStore`], origin-labelled threads, one file each
//!   (#12453 M23).
//! - `daemon` — the per-instance daemon and the `ta ask` client (#11650).
//!
//! Test: `tests` — the submodules under `ask/tests/`.

// #12831: a cited file that does not exist is not presented as a source.
pub mod cited_sources;
pub mod config;
// #11650: slice 3b, the per-instance daemon and the `ta ask` client.
pub mod daemon;
pub mod error;
// #12832: handoff claims checked against the approvals ledger.
pub mod handoff_claims;
// #12830: tool-call logging and the live-state answer check.
pub mod live_state;
// #12453: per-instance `[mcp]` scope for the ask engine.
pub mod mcp_scope;
// #12832: query terms and document titles over the OKG.
pub mod okg_docs;
pub mod okg_search;
// #12453 M10: the approval-gated handoff tool.
pub mod propose_handoff;
pub mod recall;
// #12453: concept groups for paraphrase recall.
pub mod recall_concepts;
// #12518: per-request provider usage as JSON Lines.
pub mod request_usage;
// #12832 crit 9: save claims naming an artifact rather than a file.
mod save_claims;
// #12832: the ask path's one write tool.
pub mod save_markdown;
// #12453: Slack read tools without direct messages.
pub mod slack_read;
// #12453 M23: origin-labelled threads.
pub mod threads;
pub mod tools;
pub mod turn_log;
// #12832: the title read and the writing answer check.
pub mod writing;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use trusty_code::agent_loop::{
    AgentLoop, AgentLoopConfig, AgentLoopError, CompactionConfig, Transcript,
};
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
pub use okg_search::{OKG_SEARCH_TOOL_NAME, OkgSearchTool};
pub use propose_handoff::{PROPOSE_HANDOFF_TOOL_NAME, ProposeHandoffTool};
pub use recall::recall_block;
pub use save_markdown::{FilesSession, SAVE_MARKDOWN_TOOL_NAME, SaveMarkdownTool};
pub use threads::{Origin, ThreadRef, ThreadStore};
pub use tools::{
    ASK_WRITE_TOOL, AskTools, Exclusion, READ_ONLY_MCP_TOOLS, build_registry, classify,
    serves_read_only_tools,
};
pub use turn_log::{LoadedLog, Recovery, TURN_LOG_FILE, TurnLog, TurnRecord, replay_window};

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
    /// #12453 M23: how `begin` treats an `open` turn; only the daemon,
    /// holding its ask lock, sets [`threads::OpenTurns::RecoverOrphan`].
    open_turns: threads::OpenTurns,
    /// #12832 Dc4: the UI thread whose file store `save_markdown` writes to.
    files_session: Option<FilesSession>,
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
            open_turns: threads::OpenTurns::Refuse,
            files_session: None,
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
    /// cannot be read is warned about and starts nothing; the ask then fails
    /// with the same config error it always has.
    /// Test: `tests::mcp_startup_tests::engines_sharing_the_set_spawn_each_server_once`.
    pub async fn start_mcp(&self) {
        match self.project_root() {
            Ok(root) => {
                self.mcp_tools(&root).await;
            }
            Err(e) => {
                tracing::warn!(error = %e, "ask: config unreadable; MCP servers start with the first ask");
            }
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

    /// Save this engine's files into UI thread `session`'s store; `None` (the
    /// default) saves into the thread's or the plain ask's own store.
    ///
    /// Why: #12832 Dc4 — files a chat turn saves belong to the chat UI's
    /// thread, which neither a [`ThreadRef`] (another id) nor the plain ask
    /// (`ta-ask:<id>`) names. Only a validated [`FilesSession`] is accepted.
    /// Test: `daemon::tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
    #[must_use]
    pub fn with_files_session(mut self, session: Option<FilesSession>) -> Self {
        self.files_session = session;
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
        Ok(self.ask_with_files(question, cancel).await?.0)
    }

    /// [`Self::ask_with_cancel`], with the names of the files this turn's
    /// `save_markdown` calls saved, in call order (#12832 Dc4). A repeated
    /// done thread key returns its stored reply and no files.
    /// Test: `daemon::tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
    pub async fn ask_with_files(
        &self,
        question: &str,
        cancel: Arc<AtomicBool>,
    ) -> Result<(String, Vec<String>), AskError> {
        let question = question.trim();
        if question.is_empty() {
            return Err(AskError::EmptyQuestion);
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
        let (answer, turn) = self
            .run_turns(&system, window, question, &project_root, limits, cancel)
            .await?;
        // #12830: settle the answer against what this turn actually read.
        let answer = live_state::guard_answer(&answer, &turn, question, &instructions);
        // #12832: the found document and the approvals ledger settle it too.
        let answer = writing::settle(&answer, question, &turn.calls, &self.home).await;
        // #12832: each saved file is named in the reply the log records.
        let answer = save_markdown::settle_files(&answer, &turn.calls);
        log.append(&TurnRecord::now(question, &answer))?;
        Ok((answer, save_markdown::saved_names(&turn.calls)))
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
    ) -> Result<(String, Vec<String>), AskError> {
        let store = ThreadStore::for_home(&self.home);
        let open = match store.begin(thread, question, self.open_turns)? {
            threads::Begin::Answered(reply) => return Ok((reply, Vec::new())),
            threads::Begin::Run(open) => open,
        };
        let history = open.history();
        let window = replay_window(&history, limits.max_replay_turns, limits.max_replay_chars);
        let mut system = system_prompt(&self.home, instructions);
        system.push_str(&threads::instruction_block(thread.origin));
        let text = open.text().to_string();
        match self
            .run_turns(&system, window, &text, project_root, limits, cancel)
            .await
        {
            Ok((answer, turn)) => {
                // #12830: as in a plain ask.
                let answer = live_state::guard_answer(&answer, &turn, &text, instructions);
                // #12832: as in a plain ask.
                let answer = writing::settle(&answer, &text, &turn.calls, &self.home).await;
                let answer = save_markdown::settle_files(&answer, &turn.calls);
                open.done(&answer)?;
                Ok((answer, save_markdown::saved_names(&turn.calls)))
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
    /// gets [`writing::read_titled`] too. A loop timeout logs
    /// [`timeout_log_line`] (#12832).
    /// Test: `tests::live_state_tests::each_tool_call_is_logged_with_name_server_and_outcome`,
    /// `tests::engine_tests::a_timed_out_ask_logs_one_line_with_rounds_and_calls`,
    /// `tests::live_state_tests::the_engine_reads_a_named_tool_before_a_model_that_never_calls_it`,
    /// `tests::live_state_tests::an_unavailable_or_failing_connector_is_reported_plainly`.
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
        let mcp = self.mcp_tools(project_root).await;
        // #12832: `save_markdown` writes into this thread's own file store.
        let tools = build_registry(&self.home, &mcp, &self.file_session());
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
        // #12832 crit 7: the record `save_markdown` already holds.
        let calls = tools.calls;
        let registry = live_state::logged_into(tools.registry, calls.clone());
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
        writing::read_titled(question, &self.home, &registry, &mut transcript, bound).await;
        let agent = AgentLoop::new(loop_config, Arc::clone(&self.llm), Arc::new(registry))
            .with_cancel_flag(cancel)
            // #12453 M22: the same thread id an Architect handoff carries.
            .with_session_id(crate::handoff::architect::ask_thread_id(self.home.id()));
        // #12832 (Dc4 UAT at 553b75d7e3): a timed-out ask logs one line.
        let rounds_before = assistant_rounds(&transcript);
        let started = tokio::time::Instant::now();
        let output = match agent.run_with_transcript(&mut transcript, question).await {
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

        // #12831: a cited file this ask could not read is not a source.
        let answer = cited_sources::checked(output.content.trim(), &self.home, question, &calls);
        if answer.is_empty() {
            return Err(AskError::EmptyAnswer);
        }
        let turn = live_state::Turn { engine_read, calls };
        Ok((answer.to_string(), turn))
    }

    /// The attachments session this ask's files go to: the UI thread named by
    /// [`Self::with_files_session`] (#12832 Dc4), else the thread's id, else
    /// the plain ask's one conversation id ([`crate::handoff::architect::ask_thread_id`]).
    /// Test: `tests::save_markdown_tests::a_thread_ask_saves_into_that_threads_store`,
    /// `daemon::tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
    fn file_session(&self) -> String {
        if let Some(session) = &self.files_session {
            return session.as_str().to_string();
        }
        match &self.thread {
            Some(thread) => threads::thread_id(thread.origin, &thread.key),
            None => crate::handoff::architect::ask_thread_id(self.home.id()),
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
    async fn mcp_tools(&self, project_root: &Path) -> Arc<McpToolSet> {
        // #12453: the cell is taken once, so a reset cannot swap it mid-load.
        let cell = self.mcp_set.cell();
        let set = cell
            .get_or_init(|| async { Arc::new(self.load_mcp(project_root).await) })
            .await;
        Arc::clone(set)
    }

    /// Load the MCP tool set from this engine's source.
    ///
    /// What: #11650 — spawns only the servers with at least one allowlisted
    /// tool ([`serves_read_only_tools`]); the others are never started.
    /// #12453 — honours the instance's `[mcp]` table through
    /// [`mcp_scope::scoped_servers`], and spawns an instance-scoped server
    /// (`slack-mcp`) only when that table lists it ([`mcp_scope::ask_wants`]).
    /// A malformed table is warned about and reads as no table; a scoped file
    /// that cannot be written loads no MCP server. Every server gets the full
    /// handshake bound (#12655); callers go through [`AskEngine::mcp_tools`].
    /// Test: `tests::engine_tests::only_servers_with_allowlisted_tools_are_spawned`,
    /// `tests::mcp_scope_tests::another_instance_gets_no_slack_tool`,
    /// `tests::mcp_startup_tests::a_slow_server_is_in_every_request_and_spawned_once`.
    async fn load_mcp(&self, project_root: &Path) -> McpToolSet {
        let read = read_overrides(&self.home);
        if let Some(error) = &read.error {
            tracing::warn!(path = %read.path.display(), %error, "ask: [mcp] table unreadable; using the global MCP servers");
        }
        let overrides = read.overrides;
        let wanted = |server: &str| mcp_scope::ask_wants(server, &overrides);
        let global = match &self.mcp {
            McpSource::Live if overrides.is_empty() => {
                return McpToolSet::load_only(project_root, &wanted).await;
            }
            // #12453: as `load_only`, never the operator's file under a test.
            McpSource::Live if trusty_common::running_under_test_harness() => {
                return McpToolSet::default();
            }
            McpSource::Live => match crate::mcp::shared::shared_path() {
                Ok(path) => path,
                Err(e) => {
                    tracing::warn!(error = %e, "ask: no shared MCP server file path resolves");
                    return McpToolSet::default();
                }
            },
            McpSource::At(path) => path.clone(),
        };
        match mcp_scope::scoped_servers(&global, &overrides) {
            Ok(scoped) => McpToolSet::load_at_only(scoped.path(), project_root, &wanted).await,
            Err(e) => {
                tracing::warn!(error = %e, "ask: the instance's MCP servers could not be prepared; no MCP tools this ask");
                McpToolSet::default()
            }
        }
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

/// The warn line a timed-out ask logs: instance, elapsed time, model rounds
/// completed and tool calls made (#12832, Dc4 UAT at 553b75d7e3). No content.
/// Test: `tests::engine_tests::a_timed_out_ask_logs_one_line_with_rounds_and_calls`.
pub fn timeout_log_line(
    instance: &crate::assistants::AssistantInstanceId,
    elapsed: std::time::Duration,
    rounds: usize,
    tool_calls: usize,
) -> String {
    format!(
        "ask: timed out instance={instance} elapsed_ms={} rounds={rounds} tool_calls={tool_calls}",
        elapsed.as_millis()
    )
}

/// The assistant messages in `transcript`: one per model round.
fn assistant_rounds(transcript: &Transcript) -> usize {
    transcript
        .messages()
        .iter()
        .filter(|m| m.role == "assistant")
        .count()
}

/// The system prompt: the instance's instructions, then a note naming its
/// primary OKG and the read-only tool scope. #12453 M22: it steers coding
/// requests to the Architect. #12832: the reply says the request is proposed
/// and awaiting approval, with the approve command, never "handed off".
/// #12830: it says replayed turns are not live state and a live-state answer
/// needs a tool call in this turn. #12832: it names `save_markdown`, the one
/// write, and when to use it; criterion 7: a document is exported by
/// `source`, never retyped; Dc4: two short saves ([`save_markdown::TWO_SAVES`]).
/// Test: `tests::engine_tests::a_second_ask_sees_the_first_turn`,
/// `tests::tools_tests::the_system_prompt_says_a_handoff_is_not_doing_the_work`,
/// `tests::save_markdown_tests::the_system_prompt_says_when_to_save_markdown`,
/// `tests::save_markdown_tests::the_prompt_and_tool_steer_to_two_short_saves`.
pub fn system_prompt(home: &AssistantHome, instructions: &str) -> String {
    let id = home.id();
    format!(
        "{instructions}\n\n---\n\
         Primary OKG: your knowledge graph is the store `okg://{id}` at `{okg}` \
         (search index `{index}`). Search it with the `{OKG_SEARCH_TOOL_NAME}` tool.\n\
         Your tools are read-only: you cannot run commands, change files or send messages. \
         The one exception is `{SAVE_MARKDOWN_TOOL_NAME}`: when the user asks you to write, \
         draft or save a document, save it with that tool (markdown text only, never a \
         filesystem path) and name the saved file in your reply. {two_saves} To export or save an existing \
         document, pass its title or OKG path as `source`: the tool copies the document's own \
         text. Never retype or paraphrase a document into `content`; `content` is only for \
         text you wrote.\n\
         To suggest coding work, call `{PROPOSE_HANDOFF_TOOL_NAME}` with target `architect`; the \
         Architect routes it to trusty-code or a PM. The call only records a proposal the owner \
         reviews and approves with `ta approve … --yes`; you never hand work off yourself. After \
         the call, tell the user the request is proposed and awaiting their approval, give the \
         `approve_command` it returned, and say you did not do the work yourself. Never say it \
         was handed off.\n\
         Earlier turns are a record of what was said then, not current state. To report anything \
         a tool reads (tasks, messages, files, calendars), call that tool in this turn and quote \
         only what it returns; if you cannot call it, say you cannot read live state.\n",
        instructions = instructions.trim_end(),
        // #12832 (Dc4 UAT at 553b75d7e3): two short saves, a save before a claim.
        two_saves = save_markdown::TWO_SAVES,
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
