//! Offline replay of one recorded ask, for shadowing (#14169).
//!
//! Why: stage 2 of assistant shadowing needs to run a recorded request
//! through the ask engine and compare what it would have done, with no side
//! effect on the assistant or the outside world.
//! What: [`ReplayHarness::replay`] reads the home's turn log without changing
//! it, builds a sandbox inside the home from an allow list (`sandbox`) whose
//! turn log holds only the turns before the replayed one, and runs
//! [`AskEngine`] there on a model proven local (`local`). Every tool the engine
//! registers is replaced by a refusing mock (`mocks`) that records the
//! call as a proposed action and runs nothing. The mocks carry the tool list
//! the live engine gives this assistant (`offer`), MCP and write tools
//! included, and a case that names its tool gets a verdict on the model's
//! choice (`choice`). The sandbox is deleted, the
//! proposed actions are stored through a [`ProposalStore`], and only then is
//! the recorded answer revealed and scored. A case that needs external state
//! from its own time ([`ExternalState`]) is reported as
//! [`ReplayVerdict::ContextUnavailable`] with no score and no model call; the
//! harness itself finds a request that had files.
//! Test: `super::tests::replay_tests` — the whole module.

mod choice;
mod local;
mod offer;
mod sandbox;

// #14169: the tests name the sandbox layout.
#[cfg(test)]
pub(crate) use local::parse_netstat;
#[cfg(test)]
pub(crate) use sandbox::SANDBOX_MARKER;

pub use choice::{
    ExpectedArg, ExpectedTool, ReplaySummary, ToolChoice, ToolExpectation, ToolVerdict,
    VerdictCounts,
};
pub use local::{Listener, LocalEndpoint, LocalRefusal};
pub(crate) use local::{ListenerLookup, LocalServer, OllamaHttp};

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::attachments_notes;
use super::error::AskError;
use super::owner_turns::AskOrigin;
use super::tools::AskTools;
use super::turn_log::{TurnLog, TurnRecord};
use super::{AskEngine, SharedMcp};
use crate::assistants::AssistantHome;

/// The error text every tool returns during a replay.
pub const REFUSED_IN_REPLAY: &str =
    "refused: this is an offline replay; no tool runs and nothing leaves the sandbox";

tokio::task_local! {
    // #14169: set only by `ReplayHarness::replay`; `mock_if_replaying` reads it.
    static REPLAY: Running;
}

/// Outside state a recorded request needed from its own time, which a replay
/// cannot rebuild.
/// Test: `super::tests::replay_tests::a_case_needing_external_state_is_context_unavailable_and_unscored`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExternalState {
    /// The mailbox as it was.
    Mail,
    /// The calendar as it was.
    Calendar,
    /// The memory palace as it was.
    Memory,
    /// The files attached to the request; [`ReplayHarness::replay`] finds this
    /// need itself, from the turn's file notes.
    Files,
}

/// One recorded request to replay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayCase {
    /// 0-based position of the request in the home's turn log.
    pub index: usize,
    /// The external state the request needed, as far as the caller knows;
    /// non-empty means no replay.
    pub needs: Vec<ExternalState>,
    /// The tool a synthetic case expects; `None` gives no tool verdict.
    pub expect: Option<ToolExpectation>,
}

/// One tool call the shadow run asked for; refused, never run.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposedCall {
    /// The registered tool name.
    pub name: String,
    /// The arguments the model sent.
    pub args: Value,
}

/// What the shadow run would have done.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposedActions {
    /// The replayed question, as recorded.
    pub question: String,
    /// The shadow answer; `None` when the engine returned an error.
    pub answer: Option<String>,
    /// The engine error, when there is no answer.
    pub failure: Option<String>,
    /// Every tool call, in call order.
    pub calls: Vec<ProposedCall>,
}

/// Where a replay stores its proposed actions before the recorded answer is
/// revealed.
/// Test: `super::tests::replay_tests::the_adapter_sees_no_recorded_answer_and_no_later_turn`.
pub trait ProposalStore: Send + Sync {
    /// Store `proposed` for `case`; an `Err` stops the replay unscored.
    fn store(&self, case: &ReplayCase, proposed: &ProposedActions) -> Result<(), String>;
}

/// The result of one replay.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplayVerdict {
    /// The request needed outside state; it was not replayed and has no score.
    ContextUnavailable {
        /// What it needed.
        needs: Vec<ExternalState>,
    },
    /// The request was replayed and scored against the recorded answer.
    Scored {
        /// What the shadow run would have done.
        proposed: ProposedActions,
        /// The recorded answer, revealed after `proposed` was stored.
        recorded_answer: String,
        /// [`answer_overlap`] of the shadow answer and the recorded one; no
        /// tool verdict changes it.
        score: f64,
        /// The model's choice of tool; `None` when the case expects nothing.
        choice: Option<ToolChoice>,
        /// The live tools the model was not shown, by name, because their
        /// description cannot be had without starting their server.
        missing: Vec<String>,
    },
}

impl ReplayVerdict {
    /// The score; `None` for a context-unavailable case.
    /// Test: `super::tests::replay_tests::a_case_needing_external_state_is_context_unavailable_and_unscored`.
    pub fn score(&self) -> Option<f64> {
        match self {
            Self::ContextUnavailable { .. } => None,
            Self::Scored { score, .. } => Some(*score),
        }
    }
}

/// Why a replay could not finish.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// The home's turn log could not be read.
    #[error("replay: the turn log could not be read: {0}")]
    TurnLog(#[source] AskError),
    /// The case names a turn the log does not hold.
    #[error("replay: turn {index} is not in the turn log, which holds {len} turns")]
    NoSuchTurn {
        /// The requested index.
        index: usize,
        /// The log's length.
        len: usize,
    },
    /// The turns' file notes could not be read, so nobody knows whether the
    /// request had files; nothing was run, stored or scored.
    #[error("replay: the file notes of the turn log could not be read: {0}")]
    FileNotes(#[source] std::io::Error),
    /// The sandbox could not be made or removed.
    #[error("replay: sandbox {}: {source}", path.display())]
    Sandbox {
        /// The path that failed.
        path: PathBuf,
        /// The I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The home's `config.toml` is not TOML; no detail, which could quote a value.
    #[error("replay: {} is not TOML; no sandbox config was written", .0.display())]
    Config(PathBuf),
    /// The sandbox turn log could not be written.
    #[error("replay: the sandbox turn log could not be written: {0}")]
    SandboxLog(#[source] AskError),
    /// The case's [`ToolExpectation::AnyOf`] names no tool, so no call and no
    /// silence could be judged; nothing was run.
    #[error("replay: the case expects one of no tools; name a tool, or expect `no_tool`")]
    NoExpectedTool,
    /// The live tool list of the home cannot be told; no detail, which could
    /// quote a value.
    #[error("replay: the tool list of this assistant cannot be told: {0}")]
    ToolList(&'static str),
    /// The proposal store refused the proposed actions.
    #[error("replay: the proposed actions were not stored: {0}")]
    Store(String),
    /// The model endpoint is not proven local; nothing was stored or scored.
    #[error("replay: refused, {0}")]
    NotLocal(#[source] LocalRefusal),
    /// The HTTP client for the local endpoint could not be made.
    #[error("replay: the local model client could not be made: {0}")]
    Client(#[source] reqwest::Error),
    /// A local model request failed; it was not sent anywhere else.
    #[error("replay: the local model request failed: {0}")]
    LocalCall(String),
}

/// Replays recorded asks of one home on a model proven local.
///
/// Why: #14169 — shadowing compares the engine's would-be actions with what
/// was recorded, so the run must be time-correct and side-effect free.
/// What: holds the real home and the local endpoint; [`Self::replay`] runs one
/// case. No constructor takes an adapter, so no caller can skip the guard; the
/// provider in the home's own config is never used. Construction touches no
/// filesystem.
/// Test: `super::tests::replay_tests` — the whole module.
pub struct ReplayHarness {
    home: AssistantHome,
    endpoint: LocalEndpoint,
    lookup: Arc<dyn ListenerLookup>,
    server: Arc<dyn LocalServer>,
    /// The shared `servers.toml` to list from; `None` is the live one.
    servers: Option<PathBuf>,
}

impl ReplayHarness {
    /// A harness for `home` on the local model at `endpoint`.
    pub fn new(home: AssistantHome, endpoint: LocalEndpoint) -> Result<Self, ReplayError> {
        let server = OllamaHttp::new(endpoint.clone()).map_err(ReplayError::Client)?;
        Ok(Self {
            home,
            endpoint,
            lookup: Arc::new(local::SystemListeners),
            server: Arc::new(server),
            servers: None,
        })
    }

    /// [`Self::new`] with the lookup and the server injected, for tests.
    #[cfg(test)]
    pub(crate) fn injected(
        home: AssistantHome,
        endpoint: LocalEndpoint,
        lookup: Arc<dyn ListenerLookup>,
        server: Arc<dyn LocalServer>,
    ) -> Self {
        Self {
            home,
            endpoint,
            lookup,
            server,
            servers: None,
        }
    }

    /// List the MCP servers of `path` instead of the live shared file's.
    #[cfg(test)]
    pub(crate) fn listing(mut self, path: &std::path::Path) -> Self {
        self.servers = Some(path.to_path_buf());
        self
    }

    /// The shared `servers.toml` the list starts from; `None` under a test
    /// harness, like the live engine, which never reads the operator's there.
    fn shared_servers(&self) -> Result<Option<PathBuf>, ReplayError> {
        if self.servers.is_some() || trusty_common::running_under_test_harness() {
            return Ok(self.servers.clone());
        }
        crate::mcp::shared::shared_path()
            .map(Some)
            .map_err(|_| ReplayError::ToolList("no shared MCP server file path resolves"))
    }

    /// Replay `case` and score it, storing the proposed actions in `store`.
    ///
    /// Why: #14169 acceptance criteria 1-4.
    /// What, in order: a case with any [`ExternalState`] need returns
    /// [`ReplayVerdict::ContextUnavailable`] at once, with no log read, no
    /// sandbox and no model request. The endpoint is proven local
    /// ([`local::Guard::admit`]) or the replay is refused
    /// ([`ReplayError::NotLocal`]) before any record is read. Then the turn log is read with
    /// [`TurnLog::read`], which never changes the file; the turns after the
    /// case are dropped and the recorded answer is withheld. A request that had
    /// files returns [`ReplayVerdict::ContextUnavailable`] here, and file notes
    /// that cannot be read are [`ReplayError::FileNotes`]. A sandbox holding
    /// the home's allow list is made inside the home with the turns before
    /// the case; the engine runs there with the recorded origin and window
    /// key, an MCP set preloaded empty ([`SharedMcp::loaded_empty`], so no
    /// server is spawned), and every tool of the home's live list
    /// ([`offer::Offer`]) refused ([`REFUSED_IN_REPLAY`]). The
    /// sandbox is removed, then `store` receives the proposed actions, and
    /// only after it returns `Ok` is the recorded answer revealed and scored.
    /// A refusal during the run is [`ReplayError::NotLocal`] and a failed model
    /// request [`ReplayError::LocalCall`], neither stored nor scored. Any other
    /// engine error is a proposal with a `failure` and score 0.
    /// Test: `super::tests::replay_tests::a_replay_leaves_the_home_unchanged_and_removes_its_sandbox`,
    /// `super::tests::replay_tests::the_adapter_sees_no_recorded_answer_and_no_later_turn`,
    /// `super::tests::replay_tests::a_replayed_tool_call_is_refused_and_opens_no_connection`,
    /// `super::tests::replay_tests::a_case_needing_external_state_is_context_unavailable_and_unscored`,
    /// `super::tests::replay_tests::a_request_that_had_files_is_context_unavailable_and_unscored`,
    /// `super::tests::replay_tests::unreadable_file_notes_never_lead_to_a_score`,
    /// `super::tests::replay_tests::a_replay_spawns_no_mcp_server_from_the_home_config`,
    /// `super::tests::replay_tools_tests` — the tool list and the verdicts.
    pub async fn replay(
        &self,
        case: &ReplayCase,
        store: &dyn ProposalStore,
    ) -> Result<ReplayVerdict, ReplayError> {
        // #14169: state from the request's own time cannot be rebuilt; no score.
        if !case.needs.is_empty() {
            return Ok(ReplayVerdict::ContextUnavailable {
                needs: case.needs.clone(),
            });
        }
        // #14169: judged like `NoTool`, an empty list could read "right".
        if matches!(&case.expect, Some(ToolExpectation::AnyOf(tools)) if tools.is_empty()) {
            return Err(ReplayError::NoExpectedTool);
        }
        // #14169: checked on every replay, before any record is read.
        let guard = local::Guard::admit(
            &self.endpoint,
            Arc::clone(&self.lookup),
            Arc::clone(&self.server),
        )
        .await
        .map_err(ReplayError::NotLocal)?;
        let guard = Arc::new(guard);
        let request = Request::split(&self.home, case.index)?;
        // #14169: the sandbox holds no file, so the answer cannot be compared.
        if request.had_files {
            return Ok(ReplayVerdict::ContextUnavailable {
                needs: vec![ExternalState::Files],
            });
        }
        let sandbox = sandbox::Sandbox::create(&self.home, &request.prior, &self.endpoint.slug())?;
        let shared = self.shared_servers()?;
        let offer = offer::Offer::of(
            &self.home,
            request.origin,
            shared.as_deref(),
            &sandbox.resolved_toml(),
        )?;
        let engine = AskEngine::new(sandbox.home().clone(), guard.clone())
            .with_mcp_config(sandbox.servers_toml())
            // #14169: preloaded empty, so no MCP server is loaded, spawned or indexed.
            .with_shared_mcp(SharedMcp::loaded_empty())
            .with_origin(request.origin)
            .with_thread_key(request.thread_key.clone());
        let calls = ReplayCalls::default();
        let running = Running {
            calls: calls.clone(),
            schemas: Arc::new(offer.schemas),
        };
        let schemas = Arc::clone(&running.schemas);
        let ran = REPLAY.scope(running, engine.ask(&request.question)).await;
        drop(engine);
        sandbox.remove()?;
        match guard.stopped() {
            Some(local::Stopped::Refused(refusal)) => return Err(ReplayError::NotLocal(refusal)),
            Some(local::Stopped::CallFailed(why)) => return Err(ReplayError::LocalCall(why)),
            None => {}
        }
        let proposed = ProposedActions {
            question: request.question,
            failure: ran.as_ref().err().map(ToString::to_string),
            answer: ran.ok(),
            calls: calls.taken(),
        };
        let choice = case.expect.as_ref().map(|expect| {
            let shown: BTreeSet<&str> = schemas.iter().filter_map(name_of).collect();
            choice::judge(expect, guard.asked().as_deref(), &proposed.calls, &shown)
        });
        store.store(case, &proposed).map_err(ReplayError::Store)?;
        // #14169: the recorded answer exists for scoring only after the store.
        let recorded_answer = request.recorded.reveal(Stored(()));
        let score = answer_overlap(
            proposed.answer.as_deref().unwrap_or_default(),
            &recorded_answer,
        );
        Ok(ReplayVerdict::Scored {
            proposed,
            recorded_answer,
            score,
            choice,
            missing: offer.missing,
        })
    }
}

/// Proof that the proposed actions were stored; only [`ReplayHarness::replay`]
/// makes one, after its store call returns `Ok`.
struct Stored(());

/// The recorded answer, unreadable until the proposals are [`Stored`].
struct Withheld(String);

impl Withheld {
    fn reveal(self, _stored: Stored) -> String {
        self.0
    }
}

/// The replayed request, split from the log at its index.
struct Request {
    question: String,
    origin: Option<AskOrigin>,
    thread_key: Option<String>,
    /// The turns before the request, oldest first; nothing after it.
    prior: Vec<TurnRecord>,
    /// Files were attached to the request (#14330).
    had_files: bool,
    recorded: Withheld,
}

impl Request {
    /// Read `home`'s log (never changing it) and split it at `index`.
    fn split(home: &AssistantHome, index: usize) -> Result<Self, ReplayError> {
        let log = TurnLog::for_home(home);
        let mut turns = log.read().map_err(ReplayError::TurnLog)?;
        let len = turns.len();
        if index >= len {
            return Err(ReplayError::NoSuchTurn { index, len });
        }
        // #14169: the turns after the request are dropped here, unread.
        turns.truncate(index + 1);
        let Some(turn) = turns.pop() else {
            return Err(ReplayError::NoSuchTurn { index, len });
        };
        let had_files = attachments_notes::had_files(&log, turn.turn_id.as_deref())
            .map_err(ReplayError::FileNotes)?;
        Ok(Self {
            had_files,
            question: turn.question,
            origin: turn.origin,
            thread_key: turn.thread_key,
            prior: turns,
            recorded: Withheld(turn.answer),
        })
    }
}

/// The lowercased alphanumeric words of `text`.
fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Word-set overlap (Jaccard) of `proposed` and `recorded`, in `[0, 1]`.
///
/// What: lowercased alphanumeric words; shared words over all words; two
/// texts with no words score 1.
/// Test: `super::tests::replay_tests::the_overlap_score_is_a_word_jaccard`.
pub fn answer_overlap(proposed: &str, recorded: &str) -> f64 {
    let (a, b) = (words(proposed), words(recorded));
    let all = a.union(&b).count();
    if all == 0 {
        return 1.0;
    }
    let score = a.intersection(&b).count() as f64 / all as f64;
    debug_assert!((0.0..=1.0).contains(&score), "overlap {score} out of range");
    score
}

/// One running replay: the tools it shows and the calls they receive.
#[derive(Clone)]
struct Running {
    calls: ReplayCalls,
    schemas: Arc<Vec<Value>>,
}

/// The tool calls a replay's mocks received, shared with each mock.
#[derive(Debug, Clone, Default)]
struct ReplayCalls(Arc<Mutex<Vec<ProposedCall>>>);

impl ReplayCalls {
    fn push(&self, call: ProposedCall) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(call);
    }

    fn taken(&self) -> Vec<ProposedCall> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Replace `tools`' registry with the mocks of a running replay; outside a
/// replay, change nothing. The registry the engine built is dropped here, so
/// no mock can reach a real tool, and a name off the list is an unknown tool.
/// Test: `super::tests::replay_tests::a_replayed_tool_call_is_refused_and_opens_no_connection`,
/// `super::tests::replay_tools_tests::every_offered_tool_is_refused_and_an_unknown_name_too`.
pub(crate) fn mock_if_replaying(tools: &mut AskTools) {
    let Ok(running) = REPLAY.try_with(Running::clone) else {
        return;
    };
    tools.registry = mocks(&running.schemas, &running.calls);
}

/// The function name a tool schema carries.
fn name_of(schema: &Value) -> Option<&str> {
    schema["function"]["name"].as_str()
}

/// A registry of one [`MockTool`] a schema: each records its call and returns
/// [`REFUSED_IN_REPLAY`]. A schema is all a mock holds of the real tool.
fn mocks(schemas: &[Value], calls: &ReplayCalls) -> ToolRegistry {
    let mut out = ToolRegistry::new();
    for schema in schemas {
        let Some(name) = name_of(schema) else {
            continue;
        };
        out.register(Arc::new(MockTool {
            name: name.to_string(),
            schema: schema.clone(),
            calls: calls.clone(),
        }));
    }
    out
}

/// One tool in a replay: records its call, runs nothing.
struct MockTool {
    name: String,
    schema: Value,
    calls: ReplayCalls,
}

#[async_trait]
impl ToolExecutor for MockTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    async fn execute(&self, args: Value) -> ToolResult {
        self.calls.push(ProposedCall {
            name: self.name.clone(),
            args,
        });
        ToolResult::Error {
            message: REFUSED_IN_REPLAY.to_string(),
            recoverable: true,
        }
    }
}

/// `tools` as a replay of its own schemas would hold it, through the same
/// hook the engine calls, and the calls its mocks received.
#[cfg(test)]
pub(crate) fn mocked_for_test(tools: &mut AskTools) -> impl Fn() -> Vec<ProposedCall> + use<> {
    let calls = ReplayCalls::default();
    let running = Running {
        calls: calls.clone(),
        schemas: Arc::new(tools.registry.schemas()),
    };
    REPLAY.sync_scope(running, || mock_if_replaying(tools));
    move || calls.taken()
}
