//! Process-wide event bus for real-time UI streaming (#192 Phase B; #2055
//! formalises the session-attach envelope on top of it).
//!
//! Why: The 2-second stderr polling model from #149 is slow, lossy, and only
//! handles workflow phase transitions. The UI needs immediate feedback on
//! every PM thinking turn, every sub-agent message, every tool call — across
//! both the in-process Axum server path AND the subprocess workflow path.
//! A `tokio::sync::broadcast` channel exposed via a process-global `OnceLock`
//! lets any code path emit events without threading the bus through dozens of
//! function signatures, while SSE subscribers fan out to all browsers.
//!
//! #2055 adds [`SessionEventEnvelope`](crate::events::SessionEventEnvelope): every event the `session.attach`
//! protocol (#2054) cares about is session-scoped, so the bus now carries the
//! ENVELOPE (`session_id`, a per-session monotonic `seq`, a UTC timestamp,
//! and the tagged [`Event`] payload) rather than a bare `Event`. This is the
//! same "envelope wraps a domain-tagged payload" shape as
//! `trusty-agents-common`'s `HarnessEvent`/`HarnessPayload` convention, with
//! two deliberate divergences (documented on the struct itself): `seq` is
//! PER-SESSION here (not process-global) because the session-attach
//! replay->live continuity this ticket requires is scoped to one session's
//! stream, and the payload stays a flat `#[serde(tag = "type")]` enum (not a
//! nested `{domain, event}` wrapper) because #2054 already shipped that wire
//! shape and rewriting it would break the shipped `session.attach` contract.
//! `session::registry::SessionRegistry` is the sole assigner of `seq`
//! (see its `record` method) since it already owns the per-session ring
//! buffer this must stay consistent with.
//!
//! What: Defines the `Event` enum (the tagged payload), `SessionEventEnvelope`
//! (the wire envelope), a process-global `EVENT_BUS` initialised lazily from
//! any thread carrying envelopes, helpers to publish and subscribe, and a
//! `__OMPM_EVENT__ <json>\n` stderr-relay protocol so events emitted by
//! `--workflow` subprocesses can be re-broadcast by the parent API server.
//! Test: see `events_tests` (sibling file, `#[cfg(test)]`) — `events::publish`
//! round-trips through `subscribe()`, `kind()` is pinned against the serde tag
//! for every variant, and the relay prefix is stable so the parent stderr
//! reader can detect and re-publish.
//!
//! [`Event`]: crate::events::Event

use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// Stderr line prefix used to relay events from a workflow subprocess to its
/// parent API server. The parent reads stderr line-by-line; lines starting
/// with this prefix are parsed as `Event` JSON and re-published on the
/// parent's event bus instead of being mirrored to terminal stderr.
///
/// Why: Workflow phase + agent telemetry must reach the API server even
/// though the workflow runs in a child process. Reusing the same stderr
/// channel that already carries `__OMPM_PROGRESS__` (the legacy 2s-poll
/// path) avoids inventing yet another IPC mechanism.
/// What: Match by exact byte prefix; payload after the space is one JSON
/// object decodable as `Event`. Re-exported, not declared — the marker is a
/// cross-crate wire format, so it has exactly one declaration, in
/// `trusty_agents_common::events`, which the harness-understanding assets
/// document and the session-manager prompt is built from.
/// Test: `events_tests::event_line_prefix_is_stable` and
/// `events_tests::sm_harness_doc_documents_the_prefix_tcode_emits`.
// #5129: a second copy here is what let the documented marker drift off the
// emitted one; a re-export makes that divergence impossible to write.
pub use trusty_agents_common::events::EVENT_LINE_PREFIX;

/// Capacity of the broadcast channel. Larger than `bus`'s 256 because event
/// volume is much higher (every PM thought, every agent line). 1024 keeps
/// memory bounded (~256KB at 256 bytes/event) while tolerating slow SSE
/// subscribers without dropping recent events under typical load.
const CHANNEL_CAPACITY: usize = 1024;

/// The `agent` attribution value used when a tool event's `AgentLoop` was
/// never told which agent it is running as (UI Phase 1).
///
/// Why: attribution is a builder opt-in (`AgentLoop::with_agent`), so a loop
/// built by a caller that predates it — or by a test — still has to emit
/// SOMETHING. An explicit, documented sentinel is strictly better than an
/// empty string, which a UI would render as a blank agent chip and could not
/// tell apart from a genuine empty name. Every PRODUCTION construction site
/// sets a real name, so this value appearing in a live stream is a wiring
/// bug worth seeing rather than hiding.
/// What: the literal `"unknown"`; joins against nothing in the agent-keyed
/// taxonomy, which is the point.
/// Test: `agent_loop::tests::sink_events::unattributed_loop_emits_unknown_agent`.
pub const UNATTRIBUTED_AGENT: &str = "unknown";

/// The `agent_id` attribution value used when a tool event's `AgentLoop` was
/// never told a stable per-spawn id (DOC-39 AC-13.1/13.2).
///
/// Why: mirrors [`UNATTRIBUTED_AGENT`] — a loop built before
/// `AgentLoop::with_agent_id` existed (or a test double) still has to emit
/// SOMETHING for `agent_id`, and reusing the same sentinel text keeps a
/// grep/dashboard treating "unattributed" consistently across both fields
/// rather than inventing a second magic string with no behavioural
/// difference.
/// What: the literal `"unknown"` — identical to [`UNATTRIBUTED_AGENT`], kept
/// as its own named constant purely so call sites document which fallback
/// they mean.
/// Test: `agent_loop::tests::sink_events::unattributed_loop_emits_unknown_agent`.
pub const UNATTRIBUTED_AGENT_ID: &str = "unknown";

/// One memory recalled by `recall_session`, with the flag that says whether
/// it actually reached the model (UI Phase 1; `text`/`run_id` added for
/// DOC-39 Slice C — the "what memory drove this / what was held back"
/// context-construction debugging view).
///
/// Why: see [`Event::MemoryRecalled`] — `injected` is the whole point of the
/// event. `score` rides along because the UI renders it beside the memory
/// ("41% · held"), and re-deriving it client-side is impossible: it is the
/// memory daemon's own relevance score. Before DOC-39 Slice C, `text` was
/// dropped at this exact boundary: `tools::recall_session::render_results`
/// always had the recalled content in hand (it is what gets rendered/token-
/// budgeted), but only the score and injected flag escaped into telemetry —
/// so a held-back memory could be COUNTED but never READ by the UI, which
/// defeats the "what was held back" debugging surface's entire point.
/// What: `score` is trusty-memory's relevance score for the query, verbatim.
/// `injected` is `true` when the tool's rendered result text included this
/// result whole, `false` when its token budget dropped it. `text` is the
/// recalled memory's raw content (untruncated — the same string
/// `render_results` reads from `content`), empty string when the source
/// entry carried no readable content rather than panicking. `run_id` is the
/// originating run/session identifier the daemon result was tagged with,
/// when the daemon's response carries one; `None` when absent (the current
/// `trusty-memory` `memory_recall` response shape does not yet emit this
/// field — see `docs/specs/trusty-code-harness-ui.md` §5.3 — so `None` is
/// the expected value today, not a parsing failure). Both new fields are
/// `#[serde(default)]` so a ring-buffer/transcript entry recorded before this
/// ticket still deserializes.
/// Test: `recalled_memory_round_trips_through_json`,
/// `tools::recall_session::tests::telemetry_carries_recalled_text_and_run_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecalledMemory {
    /// trusty-memory's relevance score for this result, as returned.
    pub score: f64,
    /// Whether this result entered the model's context (`false` = recalled
    /// but held back by the tool's token budget).
    pub injected: bool,
    /// The recalled memory's raw text content (DOC-39 Slice C). Empty string
    /// when the source entry carried no readable `content`.
    #[serde(default)]
    pub text: String,
    /// The originating run/session id the daemon tagged this result with, if
    /// any (DOC-39 Slice C). `None` when the daemon response carries no such
    /// field — see the struct docs.
    #[serde(default)]
    pub run_id: Option<String>,
}

/// One search hit's path and relevance score, as parsed from a
/// `search_code` call's underlying trusty-search response (UI "what drove
/// this" search-audit detail — DOC-39 Slice B).
///
/// Why: [`Event::SearchPerformed`]'s `hit_count` tells the UI HOW MANY files
/// a search touched but not WHICH ones — the audit trail's whole point is
/// tracing a change back to the exact files that surfaced it, and a bare
/// count cannot answer "was it this file". `tools::trusty_search` already
/// walks every hit out of the raw MCP response once to COUNT it; this struct
/// carries the same per-hit path/score it already has in hand from that SAME
/// walk, so no second parse pass is needed.
/// What: `path` is the hit's index-relative path when the lane reports one,
/// falling back to its absolute path otherwise (see
/// `tools::trusty_search::parse_search_hits` for exactly which JSON key is
/// read per lane). `score` is the lane's relevance score reinterpreted as
/// `f64` (matches `serde_json::Value::as_f64`'s own numeric representation,
/// regardless of the daemon's internal `f32`/`f64`); it defaults to `0.0`
/// for lanes (e.g. `grep`) whose hits carry no score at all — a real hit
/// that is merely unscored, never fabricated data.
/// Test: `search_hit_round_trips_through_json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    /// The hit's path, as reported by the trusty-search lane that served it.
    pub path: String,
    /// The lane's relevance score for this hit, or `0.0` when the lane
    /// reports no score (e.g. `grep`).
    pub score: f64,
}

/// One session-checklist step's state (#8235).
///
/// Why: a checklist whose items were plain strings would force every reader
/// (the roster, `Event::TodosChanged`, the future TUI panel) to re-parse a
/// rendered mark out of the text — the client-side derivation DOC-39 §2.1
/// C-1 forbids. The three states are Claude Code's `TodoWrite` vocabulary
/// verbatim, so a model already trained on that tool needs no translation.
/// What: serialises snake_case (`"pending"`, `"in_progress"`, `"completed"`).
/// Test: `events_tests::todos_changed_round_trips_through_json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// One step of an agent's session checklist (#8235).
///
/// Why: the element type of BOTH `Event::TodosChanged.todos` and
/// `session.get_agents`'s `AgentRosterEntry.todos`, so the streamed change
/// and the queryable roster can never drift on shape. `content` is the whole
/// payload a reader needs; Claude Code's `activeForm` is deliberately absent
/// — it doubles the text per item to carry a present-participle restatement
/// no reader here renders, and tcode treats token cost as a first-class axis
/// (`docs/trusty-code/vision-and-architecture-spec.md`).
/// What: `content` is the step, trimmed and non-empty (enforced by
/// `tools::checklist::parse_todos`, never by this struct). `status` is one of
/// [`TodoStatus`].
/// Test: `events_tests::todos_changed_round_trips_through_json`,
/// `tools::checklist::tests::*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
}

/// Real-time event types streamed to UI clients (browser, future Tauri).
///
/// Why: A single tagged enum keeps wire-format evolution tractable —
/// `serde(tag = "type")` produces `{"type":"agent_message", ...}` so the UI
/// can pattern-match on type and the back-end can grow new variants without
/// breaking older clients (unknown variants degrade to "ignored event").
/// What: Variants cover the full PM lifecycle plus a `Ping` keepalive so SSE
/// connections don't time out behind reverse proxies. `session_id` correlates
/// events to a specific task; the UI filters by session when scoped to a
/// task view.
/// Test: `event_serializes_with_type_tag` asserts the wire shape for one
/// variant; `Event::Ping` round-trips for the keepalive path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    // -- Session lifecycle --
    SessionStarted {
        session_id: String,
        project: String,
    },
    SessionDone {
        session_id: String,
        status: String,
    },
    SessionCancelled {
        session_id: String,
    },
    /// A session's lifecycle status changed (#2054 session-attach protocol).
    ///
    /// Why: `SessionStarted`/`SessionDone`/`SessionCancelled` cover the two
    /// endpoints of a session's life, but the daemon-owned `Session` model
    /// (vision spec Axiom 4) also transitions through intermediate states
    /// (e.g. `created` -> `running`) that a freshly-`session.attach`ed
    /// client should see. This variant is the generic "status is now X"
    /// signal `crate::session::registry::SessionRegistry` emits on every
    /// transition, including the two endpoints (so a client that attaches
    /// mid-stream sees a uniform status trail rather than mixing this
    /// variant with the older ones).
    /// What: `status` is a lowercase string matching
    /// `session::model::SessionStatus`'s serde representation (`"created"`,
    /// `"running"`, `"cancelled"`, `"finished"`, `"failed"`).
    /// Test: `session::registry::tests::create_publishes_started_and_status_events`.
    SessionStatusChanged {
        session_id: String,
        status: String,
    },
    /// Input was received for a session via `session.send` (#2054).
    ///
    /// Why: distinct from `AgentMessage` (sub-agent -> PM activity) —
    /// this is the client -> daemon direction. Emitting it is what makes
    /// `session.send` observably reach a freshly-`session.attach`ed client
    /// in M1, ahead of any real agent-loop wiring (`task.*`, #2056).
    /// What: `input` is the raw string the caller passed to `session.send`.
    /// Test: `session::registry::tests::send_publishes_input_event`.
    SessionInput {
        session_id: String,
        input: String,
    },

    // -- Tool lifecycle (#2055 taxonomy; emitted by #2056's agent loop) --
    /// A tool invocation began. Distinct from the older `ToolCalled` (which
    /// has no started/finished/error distinction or call-correlation id, and
    /// predates the session-attach protocol) — this is the tcode
    /// session.attach taxonomy's tool-lifecycle kind.
    ///
    /// Why: `call_id` correlates this with the matching `ToolFinished`/
    /// `ToolError` when a session runs multiple tool calls in sequence or
    /// concurrently. `agent` (UI Phase 1) is the attribution key: without it
    /// a client can only guess WHICH agent made a call by interleaving this
    /// stream with `AgentSpawned`/`AgentDone` ordering, which breaks the
    /// moment the PM and a delegated engineer have overlapping calls. It is
    /// the agent NAME (not a synthetic id) so it joins directly against the
    /// pre-existing `LlmRequested`/`LlmResponded.agent_name` and
    /// `AgentSpawned`/`AgentDone`/`PmDelegating.agent` keys — see
    /// [`UNATTRIBUTED_AGENT`] for the fallback when a loop runs unattributed.
    /// (DOC-39 AC-13.1/13.2) `agent` alone cannot distinguish two
    /// concurrently-delegated sub-agents sharing one name (e.g. two
    /// `python-engineer` delegations) — `agent_id` is the STABLE per-spawn
    /// id minted once per delegation
    /// (`runner::in_process::InProcessAgentRunner::run_pipeline`) that a
    /// client must key correlation off instead; `agent` remains the
    /// human-readable label.
    /// What: `args_preview` is truncated via `preview()` before emission.
    /// Test: `session::registry::registry_tests::record_tool_started_publishes_event`.
    ToolStarted {
        session_id: String,
        agent: String,
        /// (DOC-39 AC-13) stable per-spawn id — see the variant's own docs
        /// above. `#[serde(default)]` so a transcript recorded before this
        /// field existed still deserializes (decoding to `""`, not
        /// [`UNATTRIBUTED_AGENT_ID`]'s sentinel text).
        #[serde(default)]
        agent_id: String,
        tool: String,
        call_id: String,
        args_preview: String,
    },
    /// A tool invocation completed (success or failure signalled by `success`,
    /// not a separate error variant — use `ToolError` for exceptional
    /// failures the caller wants to narrate distinctly, e.g. a timeout).
    /// `agent` attributes the call — see [`Event::ToolStarted`]. `agent_id`
    /// (DOC-39 AC-13) is the same per-spawn stable id.
    ToolFinished {
        session_id: String,
        agent: String,
        #[serde(default)]
        agent_id: String,
        tool: String,
        call_id: String,
        success: bool,
        result_preview: String,
    },
    /// A tool invocation raised an exceptional error (as opposed to
    /// completing with `success: false`) — e.g. the tool process crashed or
    /// timed out rather than returning a normal failure result.
    /// `agent` attributes the call — see [`Event::ToolStarted`]. `agent_id`
    /// (DOC-39 AC-13) is the same per-spawn stable id.
    ToolError {
        session_id: String,
        agent: String,
        #[serde(default)]
        agent_id: String,
        tool: String,
        call_id: String,
        error: String,
    },

    // -- Structured retrieval telemetry (UI Phase 1) --
    /// A `search_code` call resolved to a concrete trusty-search lane and
    /// returned `hit_count` hits (each with its `path`/`score` in `hits`) in
    /// `latency_ms` (UI Phase 1; `hits` added DOC-39 Slice B).
    ///
    /// Why: `ToolStarted`/`ToolFinished` carry only TRUNCATED STRING
    /// PREVIEWS of a search's arguments and rendered result text. The UI's
    /// core bet is that a change is explained by the searches and memories
    /// that drove it — which needs the search's real routed lane, its hit
    /// count, and its cost as DATA, not as a prefix of prose the UI would
    /// have to re-parse. Emitted ALONGSIDE (never instead of) the generic
    /// tool events, so every existing consumer is unaffected. `hits` extends
    /// this the same way: the search-audit UI needs to know WHICH files a
    /// search touched, not just how many.
    /// What: `lane` is the lane trusty-search ACTUALLY served, which is not
    /// always the mode the model asked for: a `semantic`/`symbol` query that
    /// hits a still-building index transparently retries on the lexical lane
    /// (issue #2783), and that degraded reality is reported as
    /// `lane: "lexical"` — see `tools::trusty_search`'s `SearchLane`.
    /// `hit_count` is `None` when the lane served results whose shape this
    /// crate could not count (never a silent zero, which would read as "no
    /// hits"); `hits` is `[]` in that same uncountable case. Both come from
    /// the SAME parse of the tool's response — see
    /// `tools::trusty_search::parse_search_hits`. `latency_ms` measures the
    /// whole tool call, retry included.
    /// Test: `session::registry::registry_tests::record_search_performed_publishes_event`,
    /// `tools::trusty_search_tests::resolved_lane_reports_lexical_when_the_retry_served_it`,
    /// `search_hit_round_trips_through_json`.
    SearchPerformed {
        session_id: String,
        agent: String,
        /// (DOC-39 AC-13) the dispatching agent's stable per-spawn id — see
        /// `Event::ToolStarted`'s docs. `#[serde(default)]` for the same
        /// old-transcript-compatibility reason.
        #[serde(default)]
        agent_id: String,
        lane: String,
        query: String,
        hit_count: Option<usize>,
        /// Per-hit path + score, in the order the lane returned them
        /// (DOC-39 Slice B). `#[serde(default)]` — absent on any transcript
        /// recorded before this field existed, mirroring `agent_id`'s
        /// old-transcript-compatibility contract.
        #[serde(default)]
        hits: Vec<SearchHit>,
        latency_ms: u64,
    },
    /// A `recall_session` call recalled `results` from durable memory, each
    /// flagged with whether it actually ENTERED the model's context
    /// (UI Phase 1).
    ///
    /// Why: the differentiating UI surface distinguishes memories that were
    /// injected into context from ones that were recalled but HELD BACK —
    /// rendered as e.g. "PKCE required… 41% · held" next to the injected
    /// ones. `recall_session` has always known both the scores and which
    /// results its token budget dropped, but that knowledge died inside the
    /// tool's rendered text. This is the event that lets it out.
    /// What: `results` is ordered highest-score-first (the order the daemon
    /// returned and the tool preserved). `injected: false` means EXACTLY
    /// "recalled but not entered into context" — the tool drops WHOLE
    /// lowest-scored results to fit its token budget, so a held-back result
    /// is one the model never saw.
    /// Test: `session::registry::registry_tests::record_memory_recalled_publishes_event`,
    /// `tools::recall_session::tests::telemetry_marks_budget_dropped_results_held_back`.
    MemoryRecalled {
        session_id: String,
        agent: String,
        /// (DOC-39 AC-13) the dispatching agent's stable per-spawn id — see
        /// `Event::ToolStarted`'s docs. `#[serde(default)]` for the same
        /// old-transcript-compatibility reason.
        #[serde(default)]
        agent_id: String,
        query: String,
        results: Vec<RecalledMemory>,
    },

    // -- Diagnostics / progress / generic message (#2055 taxonomy) --
    /// A structured log line scoped to a session, for operators/UIs that
    /// want daemon-side diagnostics without parsing stderr.
    Log {
        session_id: String,
        /// `"debug"` | `"info"` | `"warn"` | `"error"`.
        level: String,
        message: String,
    },
    /// A coarse progress update for a long-running session operation.
    /// `percent` is `None` when progress isn't quantifiable (e.g. "still
    /// searching") — the UI falls back to an indeterminate spinner.
    Progress {
        session_id: String,
        message: String,
        percent: Option<f32>,
    },
    /// A generic, freeform session-scoped message that doesn't fit any more
    /// specific kind — the taxonomy's catch-all, used sparingly.
    Message {
        session_id: String,
        text: String,
    },

    // -- PM activity --
    PmThinking {
        session_id: String,
        text: String,
    },
    PmDelegating {
        session_id: String,
        agent: String,
        task_preview: String,
    },

    // -- Agent activity --
    /// A delegated sub-agent's own loop is about to start (#7940).
    ///
    /// Why: delegation was invisible to a `session.attach`ed client — a
    /// sub-agent's tool calls and message deltas arrived attributed but with
    /// nothing to say when the delegation began, what it was for, or that it
    /// was a delegation at all. This is the opening bracket a UI renders a
    /// delegation block from; [`Event::AgentDone`]/[`Event::AgentFailed`]
    /// close it.
    /// What: emitted once per `delegate_to_agent` dispatch by
    /// `runner::in_process::InProcessAgentRunner::run_pipeline` — the ONE
    /// production construction site for a delegated sub-agent loop — carrying
    /// the same `agent_id` that loop then stamps on every
    /// `ToolStarted`/`AgentMessageDelta` of its run, so a consumer can file
    /// them under this block. `task_preview` is the delegated task truncated
    /// via [`preview`]; it is `#[serde(default)]` so a transcript recorded
    /// before this field existed still deserializes.
    /// Test: `session::registry_tests::record_agent_spawned_publishes_event`,
    /// `runner::tests::delegation_emits_spawned_then_done_on_the_sink`.
    AgentSpawned {
        session_id: String,
        agent: String,
        #[serde(default)]
        agent_id: String,
        #[serde(default)]
        task_preview: String,
    },
    AgentMessage {
        session_id: String,
        agent: String,
        text: String,
    },
    /// A streamed chunk of one assistant turn's text (tcode streaming epic
    /// #3696 Slice 0 — contract only, no producer/consumer wired yet).
    ///
    /// Why: [`Event::AgentMessage`] carries a turn's full text as a single
    /// atomic event, which is fine for a batch-completed turn but cannot
    /// represent a turn arriving incrementally — the UI has nothing to render
    /// until the whole turn lands. This variant lets a producer emit the SAME
    /// turn as a sequence of deltas correlated by `turn_id`, with two
    /// intentionally-supported shapes: Gap A (a harness that only exposes a
    /// turn's full text once it is done) emits ONE delta carrying the whole
    /// turn text with `done: true`; Gap B (a harness with real token-level
    /// streaming) emits many small deltas with `done: false` followed by one
    /// final `done: true` marker. Consumers must handle both without special-
    /// casing which shape a given session uses. `agent_id` mirrors
    /// [`Event::AgentSpawned`]'s rationale — `agent` alone cannot disambiguate
    /// two concurrently-delegated sub-agents sharing one name — and this
    /// codebase runs sub-agents concurrently (`AgentLoop`/`InProcessAgentRunner`
    /// delegation), so `turn_id` scoping is a correctness requirement, not a
    /// nicety: see `turn_id`'s own note below.
    /// What: `turn_id` is opaque and MUST be unique within a session across
    /// ALL agents, INCLUDING two agents streaming concurrently — a UUID or a
    /// session-global monotonic counter satisfies this; a per-agent-local
    /// counter (e.g. each `AgentLoop` restarting its own turn counter from 0)
    /// does NOT, and would let two concurrently-streaming agents collide on
    /// the same `turn_id` and interleave into one bubble. Consumers SHOULD
    /// therefore group/concatenate deltas by the tuple `(agent_id, turn_id)`,
    /// not `turn_id` alone, as defensive practice against a producer that
    /// gets this id-scoping requirement wrong — reconstructing one turn's
    /// text is "concatenate `delta` in arrival order for one `(agent_id,
    /// turn_id)` key". `done: false` means more deltas for this key are
    /// coming; `done: true` means this turn's bubble is complete and no
    /// further deltas for this key will arrive. `agent_id` is
    /// `#[serde(default)]` so a transcript recorded before this field existed
    /// still deserializes (decoding to `""`).
    /// Test: `agent_message_delta_round_trips_through_json`,
    /// `agent_message_delta_full_text_in_one_delta_round_trips` (Gap A shape).
    AgentMessageDelta {
        session_id: String,
        agent: String,
        #[serde(default)]
        agent_id: String,
        turn_id: String,
        delta: String,
        done: bool,
    },
    /// A delegated sub-agent's loop returned normally (#7940) — the closing
    /// bracket for the [`Event::AgentSpawned`] carrying the same `agent_id`.
    /// `status` is a short label (`"success"`).
    AgentDone {
        session_id: String,
        agent: String,
        #[serde(default)]
        agent_id: String,
        status: String,
    },
    /// A delegated sub-agent's loop aborted (#7940) — the failing closing
    /// bracket for the [`Event::AgentSpawned`] carrying the same `agent_id`.
    /// `error` is the runner's error text, previewed.
    AgentFailed {
        session_id: String,
        agent: String,
        #[serde(default)]
        agent_id: String,
        error: String,
    },

    // -- Tool calls --
    ToolCalled {
        session_id: String,
        tool: String,
        preview: String,
    },
    ToolResult {
        session_id: String,
        tool: String,
        preview: String,
    },

    // -- AST analysis --
    /// Emitted when an AST-native tool performs a structural code operation
    /// (symbol lookup, edit, insert, import, validation, patch apply, or
    /// project pre-indexing). Surfaces in the REPL's thinking-step display
    /// so users can see structural analysis happening in real time.
    ///
    /// Why: AST-native tools replace whole-file rewrites with surgical edits.
    /// Without dedicated telemetry the user only sees opaque `ToolCalled`
    /// events and loses the narrative of "indexed project → looked up symbol
    /// → staged edit → applied patch". This event makes the AST narrative
    /// visible.
    /// What: `op` is a short label (`index`, `lookup`, `edit`, `insert`,
    /// `import`, `validate`, `patch`); `detail` is a human-readable
    /// substring (e.g. "42 symbols from src/" or "fn parse_args in main.rs").
    /// Test: `ast_operation_round_trips_through_subscribe` round-trips one
    /// variant through the bus.
    AstOperation {
        session_id: String,
        op: String,
        detail: String,
    },

    // -- Phase (workflow) --
    PhaseStarted {
        session_id: String,
        phase: String,
    },
    PhaseDone {
        session_id: String,
        phase: String,
        status: String,
    },
    /// #196: a phase was skipped because the active persona opts out of it.
    ///
    /// Why: Operators and the UI need visibility when persona-aware skipping
    /// changes the executed workflow shape (e.g. `[hacker]` skipping QA).
    /// Without this event the run looks like phases silently disappeared.
    /// What: Carries the phase name and the persona that triggered the skip.
    PhaseSkipped {
        session_id: String,
        phase: String,
        persona: String,
    },

    // -- Persona (workflow) --
    /// #196: emitted once per workflow run when a persona is detected from the
    /// task text. Lets the UI surface "running in \[hacker\] mode" before any
    /// phases execute, so users immediately see why the pipeline shape may
    /// differ from the default.
    PersonaDetected {
        session_id: String,
        persona: String,
    },

    // -- LLM call lifecycle (#199) --
    /// Emitted just before any LLM chat-completion HTTP call leaves the
    /// process. Pairs with `LlmResponded` so consumers can compute latency
    /// independently and surface in-flight calls in the UI.
    ///
    /// Why: Operators debugging slow runs need to see WHICH model is in flight
    /// at any moment, not just retroactively in totals. `prompt_tokens` is
    /// optional because we don't always know the prompt size up front.
    /// What: `agent_name` may be empty for top-level PM calls; `model` is the
    /// resolved provider/model string sent on the wire.
    LlmRequested {
        session_id: String,
        agent_name: String,
        model: String,
        prompt_tokens: Option<u32>,
    },

    /// Emitted after every LLM chat-completion HTTP call returns successfully.
    /// Carries the wall-clock latency so the UI can render "model X took Yms"
    /// badges without waiting for end-of-run perf aggregation.
    LlmResponded {
        session_id: String,
        agent_name: String,
        model: String,
        completion_tokens: Option<u32>,
        latency_ms: u64,
    },

    /// Emitted when an agent's actual work loop begins — distinct from
    /// `AgentSpawned`, which fires when the subprocess is kicked off.
    /// `AgentStarted` fires AFTER the spawn handshake (or at the start of an
    /// in-process runner loop) so the UI can show "spawning…" vs. "running"
    /// states. `runner_type` is one of "subprocess", "claude-code", "inline".
    /// (DOC-39 AC-13) `agent_id` — see [`Event::AgentSpawned`]'s note; not yet
    /// emitted by any production call site.
    AgentStarted {
        session_id: String,
        agent_name: String,
        #[serde(default)]
        agent_id: String,
        runner_type: String,
    },

    /// Emitted when an agent produces its final result before returning to
    /// the PM. Lets the UI render "agent X returned a Y-word report" badges
    /// without parsing the result body.
    ///
    /// Why: A coarse signal of agent productivity that complements
    /// `AgentDone`. `word_count` is a cheap whitespace-split count; status
    /// mirrors the agent's IPC status field ("success" or "error").
    ReportGenerated {
        session_id: String,
        agent_name: String,
        word_count: usize,
        status: String,
    },

    /// Emitted when a session recap is generated after N completed tasks (#371).
    /// Carries the session ID, a one-line prose summary, and structured table rows.
    /// Consumed by TUI (renders `※ recap:` banner) and SSE → GUI (RecapPanel).
    RecapGenerated {
        session_id: String,
        /// One-line prose summary, e.g. "Fixed a bug where X. Y is now deployed."
        summary: String,
        /// Structured rows for the recap table: [(step_label, result_text)]
        table_rows: Vec<(String, String)>,
    },

    // -- Search-index readiness (#2784 follow-up: UI Phase-1) --
    /// The project's trusty-search index readiness, probed once at task start.
    ///
    /// Why: cold-indexing a large repo has a real semantic warm-up window —
    /// lexical (BM25) is queryable in seconds while semantic embedding can stay
    /// `InProgress` for minutes. During that window a search returns EMPTY, and
    /// an empty result is indistinguishable from "this index is fully ready and
    /// the code genuinely isn't here" — two states that mean OPPOSITE things.
    /// `trusty_common::search_readiness` already computes this per-lane, but
    /// only ever logged it to stderr, so no UI (and no consumer of the daemon
    /// API at all) could see it. This variant is that value escaping.
    /// `state` is the field that resolves the ambiguity: a UI must NOT render
    /// "no results found" while `state == "warming"`, and a `"unavailable"`
    /// index means an empty search is likewise not evidence of absence.
    /// What: `state` is the single coarse discriminant — `"ready"` (the
    /// semantic lane is queryable; an empty search IS evidence of absence),
    /// `"warming"` (at least the semantic lane is still building; an empty
    /// search is NOT evidence of absence), or `"unavailable"` (the probe found
    /// no reachable daemon / no derivable index id — likewise not evidence of
    /// absence). It keys off `IndexReadiness::semantic_search_ready`, the
    /// module's canonical "is a search trustworthy yet" predicate, rather than
    /// requiring all three lanes — the graph/KG lane is legitimately absent on
    /// many indexes (`TRUSTY_NO_KG`), and gating `"ready"` on it would report
    /// `"warming"` forever. The per-lane `lexical_ready`/`semantic_ready`/
    /// `graph_ready` flags ship alongside so a UI can still render each lane
    /// individually. `index_id`/`lifecycle_status`/`chunk_count` are `None`
    /// exactly when `state == "unavailable"` (nothing was probed). `summary` is
    /// the same human-readable line the stderr log carries.
    /// (DOC-39 §5.6 Slice D) This event is EMITTED ONCE, at task start — a
    /// client that attaches after it fired sees nothing. `session.get_readiness`
    /// is the query counterpart: it returns the last-recorded
    /// [`IndexReadinessSnapshot`] (this variant's fields, minus `session_id`)
    /// for late attachers, so "what is readiness right now" doesn't depend on
    /// having been subscribed at the right moment.
    /// Test: `session::registry::registry_tests::record_index_readiness_*`,
    /// `session::registry::registry_tests::warming_index_is_distinguishable_from_ready_with_zero_hits`.
    IndexReadiness {
        session_id: String,
        /// `"ready"` | `"warming"` | `"unavailable"` — see the variant docs.
        state: String,
        index_id: Option<String>,
        lifecycle_status: Option<String>,
        chunk_count: Option<u64>,
        lexical_ready: bool,
        semantic_ready: bool,
        graph_ready: bool,
        summary: String,
    },

    // -- Working-context budget (epic #2343 "Infinite Sessions"; UI Phase-1) --
    /// The working-context budget after one cadence/enforcement turn boundary.
    ///
    /// Why: the Infinite Sessions guarantee — working context >= 60% of the
    /// model's window, session overhead <= 40%, at ALL times — is what makes
    /// "the workstream never ends" true. `agent_loop::cadence` recomputed that
    /// budget every single turn and then DISCARDED the result: `CadenceOutcome`
    /// was documented "for observability/tests" and observability never
    /// consumed it. Nothing could render the guarantee it enforces. This
    /// variant is that already-computed value escaping, so a UI can show a live
    /// context-budget indicator instead of the user flying blind into a
    /// compaction.
    /// What: `overhead_tokens` is the REAL measured `estimate_total_tokens` of
    /// the model-facing transcript after enforcement settled (not a
    /// projection); `overhead_cap_tokens` is the hard cap
    /// (`context_window * max_overhead_fraction_pct / 100`); `working_context_pct`
    /// and `overhead_pct` are the two derived percentages a budget meter renders
    /// (they sum to 100). `within_budget` is `false` only on cadence's one
    /// documented floor — pinned/system/user content alone exceeds the cap.
    /// `compaction_fired` marks the turns where history was actually
    /// compressed: that content was removed from the model-facing CONTEXT, never
    /// from the durable record (the summary left in its place points at
    /// `recall_session`), which is the distinction a UI should make legible
    /// rather than rendering compaction as data loss. `compaction_rounds`
    /// counts the cadence round plus every continuous-enforcement round.
    /// Emitted ONLY by the PM's persistent-session loop — cadence is PM-only by
    /// construction (`AgentLoopConfig.cadence` defaults `None`), so a delegated
    /// engineer loop never emits this.
    /// Test: `agent_loop::tests::cadence_emits_context_budget_snapshot`,
    /// `agent_loop::tests::no_context_budget_event_when_cadence_disabled`.
    ContextBudget {
        session_id: String,
        context_window_tokens: usize,
        overhead_tokens: usize,
        overhead_cap_tokens: usize,
        /// Percentage of the window left for real work. The Infinite Sessions
        /// guarantee is that this stays >= 60.
        working_context_pct: u8,
        /// Percentage of the window consumed by session overhead (<= 40).
        overhead_pct: u8,
        within_budget: bool,
        compaction_fired: bool,
        compaction_rounds: usize,
    },

    // -- Session<->workstream binding (DOC-48 §4/§5.3, issue #3298) --
    /// A session was just bound to a workstream — either the ambient default
    /// target (§4.2: `session.create`/`task.run` called with no explicit
    /// `workstream_id` while a workstream is active) or an explicit
    /// `workstream_id` param (§4.1). `session::protocol::create` and
    /// `task::protocol::task_run` are the sole emitters, each exactly once
    /// per newly-minted session that resolves a binding — a session's
    /// binding is immutable thereafter (§4.1), so this can never fire twice
    /// for the same `session_id`.
    ///
    /// Why: DOC-48 §5.3's event table lists `SessionAdded` as part of the
    /// minimal Phase 1A/1B set so a client observing
    /// `GET /workstreams/{id}/events` learns a new session joined the
    /// workstream. Session-scoped (unlike `WorkstreamActivationChanged`/
    /// `WorkstreamStateInferred` above) — published via
    /// `SessionRegistry::record`, so it flows through the SAME per-session
    /// ring buffer and live bus every other session event does. This is
    /// exactly why `crate::workstreams::sse::aggregate_live`'s dynamic
    /// per-event membership re-check (module docs) needs no change to pick
    /// it up: by the time this event is recorded, the binding write into
    /// [`crate::workstreams::store::WorkstreamStore`] has already completed,
    /// so the session is already a member of `workstream_id`'s `session_ids`
    /// when the aggregation route re-checks membership for this event.
    /// What: `workstream_id` and `session_id` are both carried (unlike
    /// §5.3's literal `{session_id, binding_time}` table, widened per this
    /// ticket's scope note so a client subscribed to one workstream's
    /// aggregate stream — which tags every forwarded event with its source
    /// `session_id` already — can also learn WHICH workstream without a
    /// second round trip); `binding_time` is the UTC instant the binding was
    /// persisted.
    /// Test: `session::protocol::workstream_binding_tests::create_binds_ambient_active_workstream`,
    /// `session::protocol::workstream_binding_tests::create_binds_explicit_workstream_overriding_ambient`,
    /// `task::protocol::tests::task_run_binds_ambient_active_workstream_and_publishes_session_added`.
    SessionAdded {
        session_id: String,
        workstream_id: String,
        binding_time: DateTime<Utc>,
    },

    /// A bound session's activity signal changed — currently fired whenever
    /// `SessionRegistry::set_run_outcome` records a completed run's turns
    /// (the natural "a turn just happened" hook; #2056's `task::executor`
    /// calls it once per finished execution).
    ///
    /// Why: DOC-48 §5.3's event table lists this alongside `SessionAdded` so
    /// a workstream observer can track which of its bound sessions are
    /// live/recently-active without polling `session.status` per id. Emitted
    /// ONLY for workstream-BOUND sessions (`Session.workstream_id` set):
    /// this is a workstream-taxonomy event (§5.3 defines it in that set),
    /// an unbound session has no workstream observer to serve — and the M1
    /// cutline e2e contract (`tests/m1_cutline_e2e.rs`) freezes the exact
    /// event-kind sequence a plain, workstream-less session emits, so
    /// firing this unconditionally would (and, in PR #3354's first cut,
    /// did) break that frozen baseline for every existing client on both
    /// transports. See `SessionRegistry::set_run_outcome`'s docs for the
    /// gate.
    /// What: `last_turn_at` is the UTC instant this update was recorded;
    /// `has_running_task` mirrors `SessionRegistry::is_executing` at that
    /// same instant (`true` while `set_run_outcome`'s caller — `run_task`'s
    /// executor — still holds the execution slot when this fires; #2056's
    /// call order means this is realistically always `false` in practice
    /// today, since the executor clears its execution slot only AFTER
    /// `set_run_outcome` returns — carried anyway so a future caller with a
    /// genuinely mid-run activity signal has a field to set it on without a
    /// schema change).
    /// Test: `session::registry_tests::set_run_outcome_publishes_activity_update_when_workstream_bound`,
    /// `session::registry_tests::set_run_outcome_stays_silent_for_unbound_session`.
    SessionActivityUpdate {
        session_id: String,
        last_turn_at: DateTime<Utc>,
        has_running_task: bool,
    },

    // -- Workstream lifecycle (DOC-48 §5.3/§6.3, issue #3297) --
    /// The daemon-wide active workstream changed: `workstream.activate`
    /// switched to a different workstream (or activated one from no prior
    /// active workstream), or `workstream.deactivate` cleared the pointer
    /// with no successor (`crate::workstreams::activation::{activate,
    /// deactivate}` are the sole emitters — see their docs).
    ///
    /// Why: DOC-48 AC-3.3 requires every client observing a workstream to
    /// learn when the active workstream changes, including a workstream that
    /// was active learning it just got DEACTIVATED (so it can stop treating
    /// itself as the ambient default target, §4.2) — not just clients of the
    /// newly-active one. `crate::events::Event` was, until now, exhaustively
    /// session-scoped (every variant but `Ping` carries a `session_id`); this
    /// is a genuinely DAEMON-scoped signal with no owning session, so it
    /// reuses the SAME global broadcast bus (the one mechanism already wired
    /// to every live SSE subscriber) rather than standing up a second,
    /// parallel channel purely to carry one event type — the aggregation
    /// route (`crate::workstreams::sse::aggregate_live`) already subscribes
    /// to this bus for its per-session fan-out, so no extra subscription is
    /// needed to also observe this variant.
    /// What: `new_active_id` is `Some(id)` for both a fresh activation (no
    /// prior active workstream) and a force-switch; `None` exactly when
    /// `workstream.deactivate` cleared the pointer with no successor — this
    /// widens DOC-48 §5.3's literal `{new_active_id: UUID, prior_id?}` table
    /// (which only anticipates a switch always landing on a new active
    /// workstream) to also cover deactivation, a case the table's shape
    /// otherwise cannot express. `prior_id` is the workstream that was active
    /// immediately before this change, `None` when there wasn't one. Emitted
    /// only when the persisted active pointer ACTUALLY changed — not on an
    /// idempotent re-activation of the already-active workstream, nor on a
    /// deactivate of a non-active workstream (both are true no-ops).
    /// Not session-scoped: `Event::session_id()` returns `None` for this
    /// variant, same as `Event::Ping`.
    /// Test: `workstreams::activation_tests::activate_with_no_prior_active_publishes_activation_changed`,
    /// `workstreams::activation_tests::activate_with_force_publishes_activation_changed_with_prior`,
    /// `workstreams::activation_tests::activate_already_active_does_not_publish`,
    /// `workstreams::activation_tests::deactivate_active_publishes_activation_changed`,
    /// `workstreams::activation_tests::deactivate_non_active_does_not_publish`.
    WorkstreamActivationChanged {
        new_active_id: Option<String>,
        prior_id: Option<String>,
    },

    /// A workstream's computed state (DOC-48 §2.2: `active | idle | closed`)
    /// actually transitioned — fired by `workstream.activate`/`deactivate`
    /// (`crate::workstreams::activation`) and `workstream.close`
    /// (`crate::workstreams::protocol::close`) whenever they change it.
    ///
    /// Why: DOC-48 §5.3's event table lists this alongside
    /// `WorkstreamActivationChanged` as part of the minimal Phase 1A set — a
    /// client observing one workstream via `GET /workstreams/{id}/events`
    /// needs to learn its OWN state changed (e.g. it was closed) even when no
    /// bound session emitted anything, the same gap `WorkstreamActivationChanged`
    /// fills for the daemon-wide active pointer.
    /// What: `workstream_id` names which workstream transitioned; `state` is
    /// its NEW state as a lowercase string (`"active"` | `"idle"` |
    /// `"closed"`) — deliberately a plain string rather than
    /// `crate::workstreams::WorkstreamState` so this module stays
    /// domain-decoupled, matching `Event::IndexReadiness`/
    /// `SessionStatusChanged`'s existing "state as a plain string"
    /// convention. `reason` is a short human-readable cause (e.g.
    /// `"activated"`, `"activated (force-switch)"`, `"deactivated"`,
    /// `"closed"`).
    /// Not session-scoped — grouped with `WorkstreamActivationChanged` and
    /// `Ping` in `session_id()`.
    /// Test: `workstreams::activation_tests::activate_with_no_prior_active_publishes_state_inferred`,
    /// `workstreams::activation_tests::activate_with_force_publishes_state_inferred_for_both`,
    /// `workstreams::activation_tests::deactivate_active_publishes_state_inferred_idle`,
    /// `workstreams::protocol_tests::close_publishes_state_inferred`.
    WorkstreamStateInferred {
        workstream_id: String,
        state: String,
        reason: String,
    },

    /// A tool call matched an `ask` permission rule and is SUSPENDED waiting
    /// for a client's answer (#7948).
    ///
    /// Why: the decision object the TUI prompt (#3422) renders. `request_id`
    /// is the correlation key the answer comes back on
    /// (`session.permission.respond`), not a tool call id — the call has not
    /// happened yet.
    /// What: `agent`/`agent_id` are the attribution pair every tool event
    /// carries. `subject` is what the tool acts on (a bash command, file
    /// paths joined by newlines), passed through
    /// `crate::permissions::redact_subject` and bounded to 500 characters; it
    /// is empty for a tool with no subject (an MCP tool). `rule` is the
    /// matching pattern in `tool` or `tool[arg]` form.
    /// Test: `permissions::tests::gate_tests::ask_emits_requested_then_resolved`,
    /// `session::registry_tests::record_permission_requested_publishes_event`.
    PermissionRequested {
        session_id: String,
        request_id: String,
        agent: String,
        agent_id: String,
        tool: String,
        subject: String,
        rule: String,
    },

    /// A suspended permission request reached a decision (#7948).
    ///
    /// Why: the explicit close for a client's prompt, so it need not infer
    /// the resolution from whatever tool event follows.
    /// What: `decision` is `allow_once`, `allow_for_session`, or `deny`;
    /// `source` is `client` (a real answer), `timeout` (no answer in time,
    /// or the request was abandoned), or `allow_asks` (approved by
    /// `--permission-mode allow-asks` with no preceding `PermissionRequested`).
    /// Test: `permissions::tests::gate_tests::ask_emits_requested_then_resolved`,
    /// `permissions::tests::gate_tests::allow_asks_mode_emits_an_audit_event`,
    /// `session::registry_tests::record_permission_resolved_publishes_event`.
    PermissionResolved {
        session_id: String,
        request_id: String,
        agent: String,
        agent_id: String,
        decision: String,
        source: String,
    },

    /// One agent replaced its session checklist (#8235).
    ///
    /// Why: `session.get_agents` is a poll, so without this event a client
    /// learns about a checklist change only on its next roster read. The
    /// event carries the WHOLE new list rather than a "re-read me" ping so a
    /// subscriber needs no follow-up RPC.
    /// What: emitted by `SessionRegistry::set_agent_todos` immediately after
    /// it writes the roster row, carrying that same list, so the streamed
    /// value and the queryable one can never disagree. `agent`/`agent_id`
    /// identify the WRITER — the checklist is per-agent (DOC-39 §4.5), so a
    /// delegated sub-agent's list never overwrites the PM's.
    /// Test: `events_tests::todos_changed_round_trips_through_json`,
    /// `session::registry_todos::tests::*`.
    TodosChanged {
        session_id: String,
        agent: String,
        agent_id: String,
        todos: Vec<TodoItem>,
    },

    // -- Keepalive --
    Ping,
}

/// A cached snapshot of the `Event::IndexReadiness` payload (DOC-39 §5.6
/// Slice D — `session.get_readiness` query RPC).
///
/// Why: `Event::IndexReadiness` above is emitted exactly once, at task start
/// — a fire-once event, not a queryable value. A UI client that attaches to
/// a session AFTER that one-time probe fired has no way to ask "what is the
/// readiness state right now"; it can only ever see events that arrive while
/// it happens to be subscribed. This struct is the field-for-field twin of
/// `Event::IndexReadiness`'s payload (deliberately excluding `session_id`,
/// which is contextual to the cache slot it lives in, not the event) so
/// `SessionRegistry` can cache the last-recorded probe per session and
/// `session.get_readiness` can hand it back verbatim to a late-attaching
/// client — one shape for both the streamed event and the query response,
/// with no independent field-naming to drift out of sync.
/// What: every field name and type matches the corresponding field on
/// `Event::IndexReadiness` exactly. `SessionRegistry::record_index_readiness`
/// builds one of these first and derives the `Event::IndexReadiness` it
/// publishes from it, so the two can never disagree.
/// Test: `session::registry_tests::record_index_readiness_caches_snapshot_for_late_query`,
/// `session::protocol_readiness::tests::get_readiness_returns_probed_snapshot_after_recording`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexReadinessSnapshot {
    /// `"ready"` | `"warming"` | `"unavailable"` — see `Event::IndexReadiness`.
    pub state: String,
    pub index_id: Option<String>,
    pub lifecycle_status: Option<String>,
    pub chunk_count: Option<u64>,
    pub lexical_ready: bool,
    pub semantic_ready: bool,
    pub graph_ready: bool,
    pub summary: String,
}

/// A cached snapshot of the `Event::ContextBudget` payload (issue #3015 —
/// `session.get_context_budget` query RPC; surfaced by PR #3014's GUI status
/// bar, which renders "budget: unavailable" waiting for exactly this API).
///
/// Why: `Event::ContextBudget` above is a per-turn STREAM value, not a
/// queryable one — a client that attaches (or reconnects) between turns has
/// no way to ask "what is the working-context budget right now"; it can only
/// ever see events that arrive while it happens to be subscribed. This is
/// the field-for-field twin of `Event::ContextBudget`'s payload (deliberately
/// excluding `session_id`, contextual to the cache slot it lives in) so
/// `SessionRegistry` can cache the last-recorded measurement per session and
/// `session.get_context_budget` can hand it back verbatim to a
/// late-attaching client — mirrors [`IndexReadinessSnapshot`] exactly.
/// What: every field name and type matches the corresponding field on
/// `Event::ContextBudget` exactly. `SessionRegistry::record_context_budget`
/// builds one of these first and derives the `Event::ContextBudget` it
/// publishes from it, so the two can never disagree. All-`Copy` (unlike
/// `IndexReadinessSnapshot`) since every field is a primitive.
/// Test: `session::registry_tests::record_context_budget_caches_snapshot_for_late_query`,
/// `session::protocol_budget::tests::get_context_budget_returns_recorded_snapshot_after_recording`.
///
/// (issue #3868) `lifetime_compaction_alarm_count` is additive and, unlike
/// every other field here, has NO twin on `Event::ContextBudget` — it is
/// deliberately absent from the per-turn stream. Why: the stream event is
/// derived once, at the moment a turn's cadence measurement lands, from
/// values the caller already computed; the alarm count instead needs a
/// `File::open` + line-scan of `agent_loop::telemetry`'s durable,
/// cross-session alarm log, which is too expensive to pay on the EVERY-TURN
/// write path (`record_context_budget`, called once per cadence tick). It is
/// therefore read fresh only in `SessionRegistry::get_context_budget` — the
/// actual RPC query path, called once per client poll — which overwrites
/// the field on the cached snapshot right before returning it; the copy
/// `record_context_budget` stores is a `0` placeholder never observed by a
/// caller. This also means a session that never fires threshold compaction
/// still gets an accurate count reflecting fires from ANY session on this
/// machine, not a stale per-session value baked in at some earlier turn. It
/// answers "has threshold compaction EVER fired under cadence, cumulative
/// across every session on this machine" — a fact with no natural
/// single-turn "stream" moment to attach to.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ContextBudgetSnapshot {
    pub context_window_tokens: usize,
    pub overhead_tokens: usize,
    pub overhead_cap_tokens: usize,
    pub working_context_pct: u8,
    pub overhead_pct: u8,
    pub within_budget: bool,
    pub compaction_fired: bool,
    pub compaction_rounds: usize,
    /// (#3868) Lifetime, cross-session count of `cadence: Some(_)`
    /// threshold-compaction fires — epic #2343's never-event alarm, made
    /// durable and reachable from the ONE RPC that's already the front door
    /// for budget state (`session.get_context_budget`) instead of requiring
    /// a second `session.get_transcript` call.
    pub lifetime_compaction_alarm_count: u64,
    /// (issues #3912, #3948) This SESSION's lowest `working_context_pct`
    /// across every cadence measurement `SessionRegistry` has recorded for
    /// it — `None` until the first measurement lands. It exists because the
    /// load-realistic compression soak (epic #3866) proved the single
    /// most-recent snapshot above (`working_context_pct`) can read 98-99%
    /// while the same session dipped to 48-60% moments earlier; a coarse
    /// poll reliably misses the turn where the floor was lowest.
    ///
    /// (#3948) Unlike `lifetime_compaction_alarm_count` above, this is NOT
    /// read fresh from a durable log at query time. It is folded in
    /// incrementally by `SessionRegistry::record_context_budget` and lives
    /// as long as the session does, which means the value is scoped to the
    /// running daemon: a restart drops the session itself, so the RPC
    /// answers `session_not_found` rather than a reset floor. Offline
    /// history stays in `compression.jsonl`, readable via
    /// `agent_loop::telemetry::session_working_context_floor`; that reader
    /// aggregates a different sample set (only turns that did compaction
    /// work, plus threshold fires), so its floor and this one can differ.
    pub working_context_pct_low_water_mark: Option<u8>,
    /// (issues #3912, #3948) How many cadence measurements
    /// `working_context_pct_low_water_mark` was computed over for this
    /// session — lets a consumer distinguish "no samples yet" (`None` above)
    /// from "exactly one, possibly unrepresentative, sample". Counts live
    /// measurements, not durable JSONL rows.
    pub working_context_pct_sample_count: usize,
    /// (issue #3911) Lifetime, cross-session count of a cadence-level
    /// 60%-floor breach (`CadenceOutcome::within_budget == false` after
    /// `cadence::enforce_budget` exhausted every eligible entry) — the
    /// backstop's own alarm, mirroring `lifetime_compaction_alarm_count`
    /// exactly but keyed to the cadence mechanism's OWN floor guarantee
    /// rather than the mechanically-independent threshold compactor's
    /// separate 75%-of-window trigger (see
    /// `agent_loop::telemetry::record_cadence_floor_breach`'s docs for why
    /// the two alarms cannot be the same counter). Same "placeholder `0` on
    /// the write path, real read on the query path" pattern.
    pub lifetime_cadence_floor_breach_count: u64,
}

/// One row in a session's RETAINED search/recall audit trail (issue #3072;
/// backs `session.get_search_audit` / `GET /sessions/{id}/search-audit` —
/// DOC-39 §4.7's Search tab (10d) and the #3027 8b monitor card).
///
/// Why: [`Event::SearchPerformed`]/[`Event::MemoryRecalled`] are emitted only
/// on the SSE stream, so a client that attaches after either fired — or never
/// opens an SSE connection at all, per DOC-39 §2.1's thin-REST-client
/// constraint — has no way to see search/recall history. This is the
/// per-record projection `SessionRegistry::push_search_audit`
/// (`session::registry_search_audit`) appends to `SessionEntry::search_audit`
/// from the SAME call `record_search_performed`/`record_memory_recalled`
/// already makes to emit the live event, so the retained list and the SSE
/// stream can never disagree about what happened. Retention is capped at
/// `session::registry_search_audit::SEARCH_AUDIT_CAP` records, oldest
/// dropped first — mirrors the ring buffer's own eviction policy, so a
/// long-running session's memory use stays bounded.
/// What: `#[serde(tag = "kind", rename_all = "snake_case")]` — `Search`
/// mirrors [`Event::SearchPerformed`]'s `lane`/`query`/`hit_count`/
/// `latency_ms` fields verbatim; per-hit path/score detail is deliberately
/// NOT retained here (`hit_count` already answers "how many" — carrying
/// every hit for up to `SEARCH_AUDIT_CAP` records would be unbounded per-hit
/// growth this audit trail does not need). `Recall` mirrors
/// [`Event::MemoryRecalled`]'s `query`, plus `result_count`/`injected_count`
/// folded from `results` (the recalled TEXT itself is likewise not retained,
/// same rationale). Both variants carry `agent`/`agent_id` (DOC-39 AC-13
/// attribution) and `at` — the wall-clock time the record was appended,
/// generated here because neither source event carries its own timestamp,
/// giving DOC-39 AC-7.2's "age" column something to compute from.
/// Test: `session::registry_search_audit::tests::*`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SearchAuditRecord {
    Search {
        agent: String,
        agent_id: String,
        lane: String,
        query: String,
        hit_count: Option<usize>,
        latency_ms: u64,
        at: DateTime<Utc>,
    },
    Recall {
        agent: String,
        agent_id: String,
        query: String,
        result_count: usize,
        injected_count: usize,
        at: DateTime<Utc>,
    },
}

impl Event {
    /// Return the event's `session_id` if it has one. Used by the SSE
    /// handler to filter the broadcast stream to a single task subscription.
    ///
    /// Why: Variants without a session (currently just `Ping`) must always
    /// pass the filter — losing keepalives would defeat their purpose.
    /// What: Returns `Some(&str)` for variants that carry a session, `None`
    /// for keepalives. The SSE filter treats `None` as "always include".
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Event::SessionStarted { session_id, .. }
            | Event::SessionDone { session_id, .. }
            | Event::SessionCancelled { session_id }
            | Event::SessionStatusChanged { session_id, .. }
            | Event::SessionInput { session_id, .. }
            | Event::ToolStarted { session_id, .. }
            | Event::ToolFinished { session_id, .. }
            | Event::ToolError { session_id, .. }
            | Event::SearchPerformed { session_id, .. }
            | Event::MemoryRecalled { session_id, .. }
            | Event::Log { session_id, .. }
            | Event::Progress { session_id, .. }
            | Event::Message { session_id, .. }
            | Event::PmThinking { session_id, .. }
            | Event::PmDelegating { session_id, .. }
            | Event::AgentSpawned { session_id, .. }
            | Event::AgentMessage { session_id, .. }
            | Event::AgentMessageDelta { session_id, .. }
            | Event::AgentDone { session_id, .. }
            | Event::AgentFailed { session_id, .. }
            | Event::ToolCalled { session_id, .. }
            | Event::ToolResult { session_id, .. }
            | Event::AstOperation { session_id, .. }
            | Event::PhaseStarted { session_id, .. }
            | Event::PhaseDone { session_id, .. }
            | Event::PhaseSkipped { session_id, .. }
            | Event::PersonaDetected { session_id, .. }
            | Event::LlmRequested { session_id, .. }
            | Event::LlmResponded { session_id, .. }
            | Event::AgentStarted { session_id, .. }
            | Event::ReportGenerated { session_id, .. }
            | Event::RecapGenerated { session_id, .. }
            | Event::IndexReadiness { session_id, .. }
            | Event::ContextBudget { session_id, .. }
            | Event::SessionAdded { session_id, .. }
            | Event::SessionActivityUpdate { session_id, .. }
            | Event::PermissionRequested { session_id, .. }
            | Event::PermissionResolved { session_id, .. }
            | Event::TodosChanged { session_id, .. } => Some(session_id),
            Event::WorkstreamActivationChanged { .. }
            | Event::WorkstreamStateInferred { .. }
            | Event::Ping => None,
        }
    }

    /// The stable `kind` string for this event — identical to the serde
    /// `"type"` tag `#[serde(tag = "type", rename_all = "snake_case")]`
    /// produces on the wire.
    ///
    /// Why (#2055): `SessionEventEnvelope` carries `kind` as a top-level
    /// field (vision spec's envelope requirement) so a client can filter/
    /// route on it without parsing into the nested `event` payload. Hand-
    /// written rather than derived from serde reflection (no such API exists
    /// without an extra dependency) — `kind_matches_serde_tag_for_every_variant`
    /// guards the two from drifting apart.
    /// What: Returns the exact snake_case tag string for every variant.
    /// Test: `kind_matches_serde_tag_for_every_variant`.
    pub fn kind(&self) -> &'static str {
        match self {
            Event::SessionStarted { .. } => "session_started",
            Event::SessionDone { .. } => "session_done",
            Event::SessionCancelled { .. } => "session_cancelled",
            Event::SessionStatusChanged { .. } => "session_status_changed",
            Event::SessionInput { .. } => "session_input",
            Event::ToolStarted { .. } => "tool_started",
            Event::ToolFinished { .. } => "tool_finished",
            Event::ToolError { .. } => "tool_error",
            Event::SearchPerformed { .. } => "search_performed",
            Event::MemoryRecalled { .. } => "memory_recalled",
            Event::Log { .. } => "log",
            Event::Progress { .. } => "progress",
            Event::Message { .. } => "message",
            Event::PmThinking { .. } => "pm_thinking",
            Event::PmDelegating { .. } => "pm_delegating",
            Event::AgentSpawned { .. } => "agent_spawned",
            Event::AgentMessage { .. } => "agent_message",
            Event::AgentMessageDelta { .. } => "agent_message_delta",
            Event::AgentDone { .. } => "agent_done",
            Event::AgentFailed { .. } => "agent_failed",
            Event::ToolCalled { .. } => "tool_called",
            Event::ToolResult { .. } => "tool_result",
            Event::AstOperation { .. } => "ast_operation",
            Event::PhaseStarted { .. } => "phase_started",
            Event::PhaseDone { .. } => "phase_done",
            Event::PhaseSkipped { .. } => "phase_skipped",
            Event::PersonaDetected { .. } => "persona_detected",
            Event::LlmRequested { .. } => "llm_requested",
            Event::LlmResponded { .. } => "llm_responded",
            Event::AgentStarted { .. } => "agent_started",
            Event::ReportGenerated { .. } => "report_generated",
            Event::RecapGenerated { .. } => "recap_generated",
            Event::IndexReadiness { .. } => "index_readiness",
            Event::ContextBudget { .. } => "context_budget",
            Event::SessionAdded { .. } => "session_added",
            Event::SessionActivityUpdate { .. } => "session_activity_update",
            Event::WorkstreamActivationChanged { .. } => "workstream_activation_changed",
            Event::WorkstreamStateInferred { .. } => "workstream_state_inferred",
            Event::PermissionRequested { .. } => "permission_requested",
            Event::PermissionResolved { .. } => "permission_resolved",
            Event::TodosChanged { .. } => "todos_changed",
            Event::Ping => "ping",
        }
    }
}

/// The stable, sequenced wire envelope for one session's event (#2055).
///
/// Why: `session.attach`'s ring-buffer replay and every live notification
/// thereafter (both STDIO `session.event` notifications and the HTTP
/// `GET /sessions/{id}/events` SSE stream) need the SAME shape so a client
/// can detect gaps and stitch replay -> live into one ordered stream. See
/// the module docs for how this aligns with / diverges from
/// `trusty-agents-common`'s `HarnessEvent` convention.
/// What: `session_id` (always present — every event this daemon emits is
/// session-scoped), `seq` (per-session monotonic, assigned by
/// `session::registry::SessionRegistry::record`, starting at 1), `at` (UTC
/// emit timestamp), `kind` (== `event.kind()`, duplicated at the top level
/// for cheap client-side filtering), and `event` (the full tagged payload).
/// `turn` (#12453 I1) is the run (`task.run`) the event belongs to, or
/// absent outside a run.
/// Test: `session_event_envelope_round_trips_through_json`,
/// `envelope_turn_stamp_round_trips_through_json`,
/// `envelope_without_turn_parses_and_serializes_without_the_key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEventEnvelope {
    pub session_id: String,
    pub seq: u64,
    pub at: DateTime<Utc>,
    pub kind: String,
    pub event: Event,
    // #12453 (I1): additive — an older client ignores the key, and an older
    // daemon's envelope (no key) reads as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<TurnStamp>,
}

/// The run an event belongs to: its id and start (#12453 I1).
///
/// Why: a client must know when a turn began and which events belong to it;
/// before this the wire carried no turn start at all. A field on every
/// in-run envelope, rather than a new `Event` variant, keeps released
/// clients working: they fail to decode an unknown variant but skip an
/// unknown field.
/// What: `turn_id` is a UUIDv4 minted per `task.run`; `started_at` is when
/// the daemon reserved the run. Stamped by `SessionRegistry::record`. The
/// `SessionDone` that `land_dead_run` (`registry_cancel.rs`) writes for a
/// crashed run carries no stamp: it releases the run slot first.
/// Test: `envelope_turn_stamp_round_trips_through_json`,
/// `session::registry_tests::envelopes_inside_a_run_carry_its_turn_stamp`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnStamp {
    pub turn_id: String,
    pub started_at: DateTime<Utc>,
}

impl SessionEventEnvelope {
    /// Build an envelope for `event`, computing `kind` from
    /// [`Event::kind`].
    ///
    /// Why: the one place `kind` is derived from `event`, so the two can
    /// never be constructed out of sync.
    /// What: `session_id`/`seq`/`at` are supplied by the caller (the
    /// registry, which owns the per-session sequence counter); `kind` is
    /// computed here.
    /// Test: `session_event_envelope_round_trips_through_json`.
    pub fn new(session_id: String, seq: u64, at: DateTime<Utc>, event: Event) -> Self {
        let kind = event.kind().to_string();
        Self {
            session_id,
            seq,
            at,
            kind,
            event,
            turn: None,
        }
    }
}

/// Process-global event bus, initialised on first access.
///
/// Why: Threading a `broadcast::Sender<SessionEventEnvelope>` through every
/// code path that might want to emit telemetry (workflow engine, agent
/// runners, ctrl) would touch hundreds of function signatures. A `OnceLock`
/// mirrors how `tracing` solves the same problem — emit-from-anywhere with
/// zero overhead when no one is listening. Carries the full envelope
/// (#2055), not a bare `Event`, since every current producer
/// (`session::registry::SessionRegistry`) and every current consumer (the
/// STDIO forwarder, the HTTP SSE route) is session-scoped and needs `seq`/
/// `at`/`kind` alongside the payload — see the module docs for the
/// `HarnessEvent` alignment/divergence rationale.
/// What: `Sender::send` is non-blocking; when there are no subscribers it
/// returns an error which we silently drop (events without listeners are
/// the expected baseline).
static EVENT_BUS: OnceLock<broadcast::Sender<SessionEventEnvelope>> = OnceLock::new();

/// Get (or initialise) the process-global event bus sender.
///
/// Why: Called from any code path that wants to emit. First call wins; all
/// subsequent calls receive the same `Sender`. Cheap (single atomic load on
/// the hot path).
/// What: Returns a clone of the global sender. The receiver half is created
/// per subscriber via `subscribe()`.
/// Test: `bus_is_singleton` confirms repeated calls return the same channel.
pub fn bus() -> broadcast::Sender<SessionEventEnvelope> {
    EVENT_BUS
        .get_or_init(|| broadcast::channel(CHANNEL_CAPACITY).0)
        .clone()
}

/// Subscribe to all future events on the global bus.
///
/// Why: SSE handlers + tests both need a fresh receiver without sharing one.
/// `broadcast::Receiver::recv` is `&mut self` so each subscriber owns one.
/// What: Returns a new `Receiver` that begins receiving events emitted after
/// the call returns. Lagged subscribers receive `RecvError::Lagged(n)` and
/// can resume.
pub fn subscribe() -> broadcast::Receiver<SessionEventEnvelope> {
    bus().subscribe()
}

/// Publish one envelope to the bus (best-effort, never panics).
///
/// Why: Most callers don't care whether anyone is listening — events are
/// telemetry, not control flow. Failures (no subscribers) are normal. The
/// envelope (not a bare `Event`) is the unit of publication so `seq`/`at`
/// travel with the payload to every subscriber, including a client that
/// only just attached.
/// What: Sends the envelope on the broadcast channel, ignoring `SendError`.
/// Test: `publish_round_trips_through_subscribe`.
pub fn publish(envelope: SessionEventEnvelope) {
    let _ = bus().send(envelope);
}

/// Publish an envelope AND emit it on stderr with the `__OMPM_EVENT__` prefix
/// so a parent process can re-broadcast on its own bus.
///
/// Why: Workflow runs spawn as `tcode --workflow ...` subprocesses of the
/// API server (`api/server.rs::run_task`). Events emitted inside that child
/// reach the parent's bus only via the existing stderr stream. This helper
/// does both in one call so emit sites don't have to know whether they're
/// running as a child.
/// What: Calls `publish(envelope.clone())` for in-process subscribers, then
/// writes one NDJSON line to stderr prefixed with `__OMPM_EVENT__ `. The
/// parent's stderr reader (in `api::server::run_task`) detects the prefix
/// and re-publishes on its own bus.
/// Test: `events_tests::sm_harness_doc_documents_the_prefix_tcode_emits`
/// covers the wire line via `format_event_line`; the stderr write itself is
/// exercised by the workflow integration path.
pub fn emit(envelope: SessionEventEnvelope) {
    let line = format_event_line(&envelope);
    publish(envelope);
    if let Some(line) = line {
        eprintln!("{line}");
    }
}

/// Format the single stderr relay line `emit` writes for `envelope`, or `None`
/// if it cannot be serialised.
///
/// Why: the relay line is a cross-process wire format, and the session
/// manager's harness-understanding doc tells an operator which prefix to look
/// for. Splitting formatting out of `emit` lets a test compare the REAL
/// emitted line against that doc instead of against a copy of the literal —
/// the divergence #5129 recorded was invisible precisely because every test
/// pinned a constant to itself.
/// What: returns `EVENT_LINE_PREFIX` concatenated with the compact JSON of the
/// envelope; `None` only on the (practically impossible) serde failure.
/// Test: `events_tests::sm_harness_doc_documents_the_prefix_tcode_emits`.
pub fn format_event_line(envelope: &SessionEventEnvelope) -> Option<String> {
    serde_json::to_string(envelope)
        .ok()
        .map(|json| format!("{EVENT_LINE_PREFIX}{json}"))
}

/// Truncate a string to at most `max` characters, appending an ellipsis
/// marker when truncation occurred. Operates on chars (not bytes) so
/// multi-byte characters are not split.
///
/// Why: Event payloads should be human-readable previews; raw multi-KB
/// agent outputs would saturate the broadcast channel and overwhelm the SSE
/// stream. Centralising preview construction keeps emit sites tidy.
/// What: Returns `s` unchanged when shorter than `max`; otherwise returns
/// the first `max` chars plus a Unicode horizontal ellipsis.
pub fn preview(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('\u{2026}');
    out
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
