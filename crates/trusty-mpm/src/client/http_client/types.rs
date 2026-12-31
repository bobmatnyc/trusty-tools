//! Wire types for the daemon HTTP API.
//!
//! Why: keeping the serde structs in a dedicated file lets the client impl stay
//! focused on HTTP logic and keeps each file under the 500-SLOC cap.
//! What: all request/response structs deserialized from the daemon's JSON API.
//! Test: `session_row_deserializes_tmux_name` and the other struct tests in
//! `tests.rs` exercise these shapes.

use serde::{Deserialize, Serialize};

use crate::core::session::{SessionId, SessionStatus};

/// One session row as returned by `GET /sessions`.
///
/// Why: the UIs render sessions and resolve action targets from this shape.
/// What: mirrors the daemon's `Session` serde output, keeping only the fields
/// every UI consumes.
/// Test: `session_row_deserializes_tmux_name`.
#[derive(Debug, Clone, Deserialize)]
pub struct SessionRow {
    /// Session id (UUID), serialized by the daemon as a bare string.
    pub id: SessionId,
    /// Working directory.
    pub workdir: String,
    /// Lifecycle status.
    pub status: SessionStatus,
    /// Number of active delegations.
    #[serde(default)]
    pub active_delegations: u32,
    /// Friendly tmux session name (`tm-<adjective>-<noun>`).
    ///
    /// Why: session action endpoints resolve their `{id}` path segment against
    /// this friendly name; the UIs use it as the action target rather than the
    /// raw UUID.
    /// Test: `session_row_deserializes_tmux_name`.
    #[serde(default)]
    pub tmux_name: String,
    /// Last-seen timestamp from the daemon, serialized as
    /// `{"secs_since_epoch": u64, "nanos_since_epoch": u32}`.
    ///
    /// Why: recency tie-breaking for `connect` workdir-prefix resolution.
    /// What: deserialized from the daemon's `SystemTime` serde output; defaults
    /// to `{"secs_since_epoch":0}` when absent.
    #[serde(default)]
    pub last_seen: LastSeen,
}

/// Serde shape for `SystemTime` as emitted by the daemon.
///
/// Why: `serde` serializes `SystemTime` as a struct, not a plain integer; only
/// the seconds component is needed for recency comparison.
/// What: a single `secs_since_epoch` field, defaulting to zero.
/// Test: covered by `session_row_deserializes_tmux_name`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct LastSeen {
    /// Whole seconds since the Unix epoch.
    #[serde(default)]
    pub secs_since_epoch: u64,
}

/// One hook-event row as returned by `GET /events`.
///
/// Why: the dashboard's event panel renders the daemon's live hook feed.
/// What: mirrors the serde output of `HookEventRecord`.
/// Test: `events_deserialize_from_record_shape`.
#[derive(Debug, Clone, Deserialize)]
pub struct EventRow {
    /// Originating session id (UUID, serialized by the daemon as a bare string).
    pub session: SessionId,
    /// Claude Code hook event (e.g. `PreToolUse`).
    pub event: crate::core::hook::HookEvent,
    /// RFC3339 timestamp the daemon received the event.
    pub at: String,
    /// Opaque event payload; defaults to `Null` when the daemon omits it.
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// One circuit-breaker row as returned by `GET /breakers`.
///
/// Why: the dashboard's breaker panel shows which agents have tripped.
/// What: the agent name plus the flattened breaker state and failure count.
/// Test: `breakers_deserialize_from_api_shape`.
#[derive(Debug, Clone, Deserialize)]
pub struct BreakerRow {
    /// Agent name the breaker guards.
    pub agent: String,
    /// Breaker state: `closed` / `open` / `half_open`.
    pub state: String,
    /// Consecutive failures observed since the last success.
    pub consecutive_failures: u32,
}

/// One tmux session row as returned by `GET /tmux/sessions`.
///
/// Why: the Telegram `/tmux` command lists every tmux session on the host and
/// offers an "Adopt" button for the ones trusty-mpm does not yet manage.
/// What: the session name plus whether trusty-mpm manages it.
/// Test: `tmux_session_row_accepts_name`.
#[derive(Debug, Clone)]
pub struct TmuxSessionRow {
    /// tmux session name.
    pub name: String,
    /// True when the session's origin is `trusty_mpm` (already managed).
    pub managed: bool,
}

/// One discovered Claude Code project as returned by `GET /projects/discover`.
///
/// Why: the Telegram `/projects` command lists projects mined from
/// `~/.claude/projects/` for one-tap registration.
/// What: the absolute project path, its recorded session count, and the
/// ISO-8601 last-session time when present.
/// Test: covered by the executor's projects test.
#[derive(Debug, Clone, Deserialize)]
pub struct DiscoveredProjectRow {
    /// Absolute project path.
    pub path: String,
    /// Number of recorded Claude Code sessions for the project.
    #[serde(default)]
    pub session_count: usize,
    /// ISO-8601 last-session timestamp, or `None` when the project has none.
    #[serde(default)]
    pub last_session: Option<String>,
}

/// One Claude Code config recommendation from `GET /claude-config`.
///
/// Why: the `/config` command surfaces analyzer recommendations to the operator.
/// What: the recommendation id and its human-readable message.
/// Test: covered by the executor's config tests.
#[derive(Debug, Clone)]
pub struct ConfigRecommendation {
    /// Stable recommendation id (used to apply it).
    pub id: String,
    /// Human-readable description of the recommendation.
    pub message: String,
}

/// Overseer status as returned by `GET /overseer`.
///
/// Why: the `/overseer` command reports whether oversight is active.
/// What: the enabled flag, the handler name, and the recent decision counts.
/// Test: covered by the executor's overseer test.
#[derive(Debug, Clone)]
pub struct OverseerSnapshot {
    /// Whether the overseer is enabled.
    pub enabled: bool,
    /// Active overseer strategy name.
    pub handler: String,
    /// Recent allow / block / flag decision counts.
    pub decisions: (u64, u64, u64),
}

/// Response body of `POST /pair/request`.
///
/// Why: `tm pair` shows the code and its TTL to the operator.
/// What: the generated pairing code and its lifetime in seconds.
/// Test: covered by the executor's pairing test.
#[derive(Debug, Clone, Deserialize)]
pub struct PairRequest {
    /// One-time pairing code (six uppercase alphanumeric characters).
    pub code: String,
    /// Seconds until the code expires.
    #[serde(default)]
    pub expires_in_seconds: u64,
}

/// Response body of `POST /pair/confirm`.
///
/// Why: the bot's `/pair` flow reports success or the failure reason.
/// What: the success flag, the registered chat id, and an optional error.
/// Test: covered by the executor's pairing test.
#[derive(Debug, Clone, Deserialize)]
pub struct PairConfirm {
    /// Whether the code was valid and the chat is now paired.
    pub success: bool,
    /// The chat id that was registered, when `success` is true.
    #[serde(default)]
    pub chat_id: Option<i64>,
    /// Failure reason, when `success` is false.
    #[serde(default)]
    pub error: Option<String>,
}

/// Response body of `GET /pair/status`.
///
/// Why: the `/start` command branches on whether the daemon is already paired.
/// What: the paired flag and the registered chat id when present.
/// Test: covered by the executor's pairing test.
#[derive(Debug, Clone, Deserialize)]
pub struct PairStatus {
    /// Whether a chat is currently paired with the daemon.
    pub paired: bool,
    /// The paired chat id, when `paired` is true.
    #[serde(default)]
    pub chat_id: Option<i64>,
}

/// One message in an LLM chat conversation.
///
/// Why: the `/chat` command (TUI) and free-text Telegram messages route to the
/// daemon's `POST /llm/chat`, which keeps no chat state of its own — the UI
/// holds the rolling history and sends it with each turn.
/// What: a `role` (`"user"` or `"assistant"`) and the message `content`,
/// wire-compatible with the daemon's `ChatMessage`.
/// Test: `llm_chat_message_round_trips`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Message role: `"user"` or `"assistant"`.
    pub role: String,
    /// Message text content.
    pub content: String,
}

impl ChatMessage {
    /// A user-authored chat message.
    ///
    /// Why: UIs threading a rolling conversation window need to append the
    /// operator's turn; a named constructor keeps `role` strings out of call
    /// sites.
    /// What: builds a `ChatMessage` with `role = "user"`.
    /// Test: `chat_message_constructors_set_role`.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: content.into(),
        }
    }

    /// An assistant-authored chat message.
    ///
    /// Why: the counterpart to [`Self::user`] for appending the reply turn.
    /// What: builds a `ChatMessage` with `role = "assistant"`.
    /// Test: `chat_message_constructors_set_role`.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.into(),
        }
    }
}

/// Outcome of a `POST /llm/chat` call.
///
/// Why: the caller needs both the assistant's reply and the updated history so
/// it can persist the conversation window for the next turn.
/// What: the assistant `reply` text and the updated `history`.
/// Test: `llm_chat_response_deserializes`.
#[derive(Debug, Clone, Deserialize)]
pub struct LlmChatOutcome {
    /// The assistant's reply text.
    pub reply: String,
    /// The updated conversation history, ready for the next turn.
    #[serde(default)]
    pub history: Vec<ChatMessage>,
}

/// One session row inside a [`CoordinatorContext`].
///
/// Why: the TUI/GUI coordinator sidebar renders each session's name, status,
/// and a recent-output excerpt; this mirrors the daemon's `SessionSummary`.
/// What: identity fields plus the captured tail of the session's tmux pane.
/// Test: `coordinator_context_deserializes`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CoordinatorSession {
    /// Session id (UUID string).
    pub id: String,
    /// tmux session name, e.g. `tm-aipowerranking-01`.
    pub name: String,
    /// Short routing prefix, e.g. `aipowerranking`.
    pub prefix: String,
    /// Working directory the session runs in.
    pub workdir: String,
    /// Lifecycle status word: `Active` / `Paused` / `Stopped` / ….
    pub status: String,
    /// Number of active delegations the session has running.
    #[serde(default)]
    pub active_delegations: u32,
    /// Recent lines captured from the session's pane.
    #[serde(default)]
    pub recent_output: Vec<String>,
    /// The latest daemon-cached LLM summary for this session, if one exists.
    ///
    /// Why: the sessions TUI renders a per-session summary bullet (DOC-16 §4.3)
    /// from the daemon's cached summary (#1275). `#[serde(default)]` keeps the
    /// client tolerant of an OLDER daemon that omits the field — it deserializes
    /// to `None` rather than failing.
    /// What: an optional single-line summary string.
    /// Test: `coordinator_session_tolerates_missing_summary_fields`.
    #[serde(default)]
    pub last_summary: Option<String>,
    /// Whether an inference call for this session is currently in flight.
    ///
    /// Why: the TUI blinks the bullet while a session is actively summarizing
    /// (DOC-16 §3.3, D1). `#[serde(default)]` defaults this to `false` against an
    /// older daemon that does not emit it (never blink — §3.3 error condition).
    /// What: a boolean in-flight flag.
    /// Test: `coordinator_session_tolerates_missing_summary_fields`.
    #[serde(default)]
    pub summarizing: bool,
}

/// Snapshot returned by `GET /api/v1/sessions/context`.
///
/// Why: the coordinator UI displays the per-session summaries that the daemon's
/// coordinator reasons over; this is the deserialized view of that snapshot.
/// What: the per-session summaries (the `recent_events` field is intentionally
/// ignored — the UIs only need the session list).
/// Test: `coordinator_context_deserializes`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CoordinatorContext {
    /// Per-session activity summaries.
    #[serde(default)]
    pub sessions: Vec<CoordinatorSession>,
}

/// Outcome of a `POST /api/v1/sessions/chat` call.
///
/// Why: a coordinator message resolves to either a routed command, an LLM
/// answer, or — on the action-capable path (`actions: true`, #1283) — an LLM
/// answer plus an audit trail of the managed verbs the session-manager invoked
/// inline; the caller renders all three from this one shape.
/// What: the `reply` text; `routed_to_session` and `command_output` are
/// populated only when the message was routed to a session by `@prefix:`;
/// `actions_taken` lists the verbs executed this turn (only when `actions: true`
/// routed the SM branch and at least one verb ran), and `conv_id` echoes the SM
/// conversation id so a follow-up turn can continue the same rolling context.
/// Test: `coordinator_chat_outcome_deserializes`,
/// `coordinator_chat_outcome_deserializes_actions`.
#[derive(Debug, Clone, Deserialize)]
pub struct CoordinatorChatOutcome {
    /// The assistant reply, or a note about the routed command.
    pub reply: String,
    /// tmux name of the session a prefixed message was routed to, if any.
    #[serde(default)]
    pub routed_to_session: Option<String>,
    /// Captured pane output from a routed command, if any.
    #[serde(default)]
    pub command_output: Option<String>,
    /// The managed verbs the SM invoked inline this turn, in order, for the
    /// operator's audit trail. Absent (`None`) on the text-only, legacy, and
    /// prefix paths and when no verb ran; `Some([...])` only when at least one
    /// verb executed on the `actions: true` path.
    #[serde(default)]
    pub actions_taken: Option<Vec<String>>,
    /// The SM conversation id this turn used, echoed so a follow-up can continue
    /// the same rolling context. Present only on the SM (action-capable) path.
    #[serde(default)]
    pub conv_id: Option<String>,
}

// ── Managed session-manager wire types (`/api/v1/sessions/managed/*`) ───────────
//
// These mirror the daemon-side DTOs in `crate::daemon::managed_routes` field-for-
// field so serde round-trips across the HTTP boundary. The struct names carry a
// `Managed` prefix to avoid colliding with the existing `client::result::
// SessionSummary` re-export; serde keys (not Rust type names) are what the wire
// contract pins, so the prefix is cosmetic.

/// One managed session as returned by the list/get endpoints.
///
/// Why: every managed-session UI (the `tm` CLI today, STUI #1272 and TELUI #1433
/// next) renders the same flat, string-typed summary; a shared client type keeps
/// them off the daemon's internal record shape and off hand-rolled structs.
/// What: mirrors `daemon::managed_routes::SessionSummary` field-for-field.
/// Test: `managed_session_summary_deserializes`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedSessionSummary {
    /// Managed session id (UUID string).
    pub id: String,
    /// tmux session name.
    pub name: String,
    /// Lifecycle state word (#3302: reconciled against LIVE tmux for DISPLAY
    /// by the list/get endpoints — an `active`/`stopped` record whose tmux
    /// session is absent/present is shown as `stopped`/`active` regardless of
    /// what is actually persisted). Use [`Self::persisted_state`], not this
    /// field, for any RESUME/RESTART decision (#3531).
    pub state: String,
    /// The RAW, un-reconciled lifecycle state exactly as persisted in the
    /// daemon's store, mirroring
    /// `daemon::managed_routes::SessionSummary::persisted_state` field-for-field
    /// (additive; #3531).
    ///
    /// Why: the daemon's own `/resume` endpoint validates a restart against
    /// the PERSISTED state only, with no idea a caller's copy of `state` was
    /// display-reconciled. Before this field existed, a zombie session
    /// (record still `active`/`provisioning` but its tmux pane gone) had its
    /// displayed `state` collapsed to `stopped` — indistinguishable, from the
    /// CLI's point of view, from a session that is GENUINELY stopped. The
    /// CLI's own zombie auto-reconcile
    /// (`bin/tm/commands/guided_resume::plan_resume`) then misclassified the
    /// zombie as a plain restart instead of a reconcile-then-restart, and the
    /// daemon's `/resume` rejected it with a 409 — the #3531 dead-end.
    /// Resume/restart decisions must key off THIS field.
    /// `#[serde(default)]` keeps the client tolerant of an OLDER daemon that
    /// omits it — it deserializes to `None`, and callers fall back to `state`
    /// (the pre-#3531 behavior).
    /// What: `Some(<raw state>)` when the daemon sends it; `None` for an older
    /// daemon.
    /// Test: `guided_resume_plan_resume_prefers_persisted_state_over_display_state`
    /// in `bin/tm/tests_behavior_c_tests.rs`.
    #[serde(default)]
    pub persisted_state: Option<String>,
    /// Provisioned workspace path, if any.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Repository URL the session was provisioned from.
    #[serde(default)]
    pub repo_url: Option<String>,
    /// Git branch or ref checked out.
    #[serde(default)]
    pub branch: Option<String>,
    /// Creation timestamp (RFC 3339), `None` when the daemon omits it.
    #[serde(default)]
    pub created_at: Option<String>,
    /// Last-activity timestamp (RFC 3339), if any.
    #[serde(default)]
    pub last_activity_at: Option<String>,
    /// A pending decision question, if surfaced.
    #[serde(default)]
    pub pending_decision: Option<String>,
    /// Proposed default answer to the pending decision.
    #[serde(default)]
    pub proposed_default: Option<String>,
    /// Source project identity (`owner/repo`) for in-project sessions (#1730).
    ///
    /// Why: in-project sessions record which GitHub project they belong to so
    /// callers can filter sessions by project via `?source_id=`. `None` for
    /// sessions created outside the in-project spawn path.
    #[serde(default)]
    pub source_id: Option<String>,
    /// Task description for the session (additive field; absent for legacy records).
    ///
    /// Why: the `tm session ls` table needs a task column to distinguish sessions
    /// without attaching; this mirrors the `SessionRecord::task` field now surfaced
    /// in `SessionSummary`. Old daemon responses without the field deserialize as
    /// `None`.
    #[serde(default)]
    pub task: Option<String>,
    /// Working directory for the session (additive; absent for legacy records).
    ///
    /// Why: `tm session info` and the ls table need to show where the session is
    /// running; this mirrors `SessionRecord::cwd` now surfaced in `SessionSummary`.
    /// Old daemon responses without the field deserialize as `None`.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Captured Claude Code conversation id, if any (additive; #2023 C).
    ///
    /// Why: the bare-`tm` in-pane relaunch path needs this to build the same
    /// `--resume <id>` command the tmux-pane resume path uses. `None` for
    /// sessions with no captured conversation id or predating this field.
    #[serde(default)]
    pub claude_session_id: Option<String>,
    /// The Deliverable this session is working on, if bound (DOC-35 §10.6,
    /// #2379; additive — absent for legacy records and sessions with no
    /// link). Mirrors `daemon::managed_routes::SessionSummary::deliverable_id`
    /// field-for-field; a bare UUID string, not the typed `DeliverableId` (the
    /// client keeps wire DTOs string-typed, matching every other id field on
    /// this struct).
    ///
    /// Why: the `tm projects` TUI's Sessions pane (#2383) renders a glyph on
    /// any row whose `deliverable_id` is `Some`, distinguishing a resolved
    /// link (matches a Deliverable the pane also fetched) from a dangling one
    /// (the id no longer resolves — e.g. the Deliverable was deleted out from
    /// under the session).
    #[serde(default)]
    pub deliverable_id: Option<String>,
    /// The tmux `pane_id` of this session's original pane, if captured
    /// (additive; #2453 review finding 1, round 2).
    ///
    /// Why: the bare-`tm` in-pane relaunch's nested-session guard
    /// (`bin/tm/commands/guided.rs`) compares THIS against the CURRENT
    /// pane's own `tmux display-message -p '#{pane_id}'` to confirm pane-level
    /// identity before driving a destructive `exec` — a session-name or
    /// process-env-var match alone was proven insufficient (tmux's
    /// session-scoped `set-environment` is inherited by sibling panes
    /// created afterward). `None` for legacy records or when the driver
    /// could not resolve one; the gate treats `None` as "unconfirmed."
    #[serde(default)]
    pub pane_id: Option<String>,
    /// Delivery status of the turnkey `--task` pane injection, if injection
    /// was ever attempted for this session (additive; #2364). Mirrors
    /// `daemon::managed_routes::SessionSummary::injection_status`
    /// field-for-field: `"pending"` | `"success"` | `"failed_timeout"` |
    /// `"failed_session_died"`, or `None` when injection never applied
    /// (opted out, empty task, non-Claude-Code runtime, or a spawn that
    /// never reached `Active`).
    ///
    /// Why: lets `tm session info`/`tm sessions ls` poll delivery status
    /// instead of blind-waiting on `tm session activity`. Old daemon
    /// responses without the field deserialize as `None`.
    #[serde(default)]
    pub injection_status: Option<String>,
    /// True when this session is a dead pick: `stopped`/`errored` AND no
    /// workdir candidate exists on disk any more, so a resume/restart is
    /// guaranteed to fail (additive; #2595). Mirrors
    /// `daemon::managed_routes::SessionSummary::unresumable` field-for-field.
    ///
    /// Why: the guided-default picker, the `tm ls` picker, and `tm sessions
    /// ls` all read this list endpoint and must not offer — or must clearly
    /// mark — a session whose workspace was GC-pruned; computing the
    /// filesystem probe server-side (once) and shipping the verdict on the
    /// wire keeps the CLI's picker/table logic pure and I/O-free.
    /// `#[serde(default)]` keeps the client tolerant of an OLDER daemon that
    /// omits the field — it deserializes to `false` (never spuriously flags a
    /// session dead against a daemon that hasn't shipped this yet).
    /// What: a plain bool, `false` for every session except a dead
    /// `stopped`/`errored` pick.
    /// Test: `managed_session_summary_deserializes_unresumable_flag`.
    #[serde(default)]
    pub unresumable: bool,
    /// True when this session's deployed `.claude/{agents,skills}` have
    /// drifted from the current bundled/catalog source (additive; issue
    /// #2444). Mirrors `daemon::managed_routes::SessionSummary::stale_assets`
    /// field-for-field.
    ///
    /// Why: `#2002`'s asset deployment is one-shot at launch — a long-lived
    /// session never re-syncs when the catalog/bundled source changes
    /// underneath it. Surfacing this on the wire lets `tm sessions ls` mark
    /// exactly which sessions need `tm sessions sync-assets` run against
    /// them. `#[serde(default)]` keeps the client tolerant of an OLDER
    /// daemon that omits the field — it deserializes to `false`.
    /// What: a plain bool, `false` unless the daemon's staleness probe
    /// (`Active`/`Stopped`/`Errored` sessions only) flagged drift.
    /// Test: `managed_session_summary_deserializes_stale_assets_flag`.
    #[serde(default)]
    pub stale_assets: bool,
    /// True when the daemon did NOT determine `stale_assets` for this session
    /// even though checking it would be meaningful (issue #4322). Mirrors
    /// `daemon::managed_routes::SessionSummary::stale_assets_unchecked`
    /// field-for-field.
    ///
    /// Why: the fleet list stopped probing `Stopped` sessions (their
    /// per-session filesystem comparison dominated cold `tm ls` latency), so
    /// `stale_assets: false` on those rows means "not determined", NOT
    /// "fresh". Carrying that distinction on the wire is what lets
    /// `render_session_table` print an honest `[assets ?]` instead of silently
    /// implying freshness. `#[serde(default)]` keeps the client tolerant of an
    /// OLDER daemon that omits the field — `false` is exactly right there,
    /// since such a daemon probed every meaningful state.
    /// What: a plain bool, `true` only for `stopped` rows from a daemon that
    /// carries this fix.
    /// Test: `managed_session_summary_defaults_stale_assets_unchecked_false`.
    #[serde(default)]
    pub stale_assets_unchecked: bool,
    /// True when a tmux client is currently ATTACHED to this session (live-tmux
    /// reconciliation; mirrors `daemon::managed_routes::SessionSummary::attached`).
    ///
    /// Why: the list handler reconciles the displayed state against real tmux so
    /// a running/attached session never reads as `(stopped)` in `tm ls`. This
    /// flag lets the picker/table render `attached` and offer connect rather
    /// than a destructive restart. `#[serde(default)]` keeps the client tolerant
    /// of an OLDER daemon that omits the field — it deserializes to `false`.
    /// What: a plain bool, `false` unless the daemon found a client attached.
    /// Test: rendered by the `tm ls` picker/table.
    #[serde(default)]
    pub attached: bool,
    /// Stable, daemon-lifetime `tm ls` slot number (additive; issue #3034).
    /// Mirrors `daemon::managed_routes::SessionSummary::slot` field-for-field.
    ///
    /// Why: renumbering sessions on every fetch let an operator (or PM agent)
    /// holding a number from an earlier listing act on the WRONG session once
    /// a delete shifted every later row down. The daemon now assigns each
    /// session a number once, for the life of the daemon process, and never
    /// reuses it — every by-number CLI surface (the picker, `d<N>` delete)
    /// must read THIS field rather than recomputing a positional index.
    /// `#[serde(default)]` keeps the client tolerant of an older daemon that
    /// omits the field — it deserializes to `0`, an otherwise-unassigned
    /// sentinel (slots are 1-based).
    /// Test: `managed_session_summary_deserializes_slot_and_deleted`.
    #[serde(default)]
    pub slot: u32,
    /// True when this row is a tombstone placeholder for a deleted slot
    /// (additive; issue #3034). Mirrors
    /// `daemon::managed_routes::SessionSummary::deleted` field-for-field.
    ///
    /// Why: Bob's requirement — a deleted session's slot renders as
    /// `-- deleted --` instead of disappearing, so the operator never mistakes
    /// a shifted neighbor for the session they meant. Every other field is
    /// blank when this is `true`.
    /// What: `#[serde(default)]` keeps the client tolerant of an older daemon
    /// that omits the field — it deserializes to `false`.
    /// Test: `managed_session_summary_deserializes_slot_and_deleted`.
    #[serde(default)]
    pub deleted: bool,
    /// Why the supervisor has stopped auto-resuming this session, if it has
    /// (#6568).
    ///
    /// Why: a parked session renders exactly like an idle stopped one, and the
    /// difference is that nothing will ever revive it. Carrying the reason to
    /// the CLI lets `tm session ls` mark the row and `tm session status` print
    /// the whole sentence, including how to clear it.
    /// What: `Some(<reason>)` when the daemon reports one — mirroring
    /// `daemon::managed_routes::SessionSummary::auto_resume_parked`, whose value
    /// comes from `SessionRecord::auto_resume_park_reason`, or from
    /// `ended_in_error_reason` for a `tcode` run that ended in error (#13833).
    /// `#[serde(default)]`
    /// keeps an older daemon that omits the field deserializable; it reads as
    /// "not parked", which is what such a daemon means.
    /// Test: `format_state_column_appends_resume_parked_marker` in
    /// `commands::managed_tests`.
    #[serde(default)]
    pub auto_resume_parked: Option<String>,
    /// #14511: why the last relaunch started a new conversation, mirroring
    /// `daemon::managed_routes::SessionSummary::conversation_lost`. `None` when
    /// it did not, or from an older daemon.
    /// Test: `ls_row_says_why_a_conversation_was_not_resumed_14511`.
    #[serde(default)]
    pub conversation_lost: Option<String>,
    /// #14843: why a worker launch runs without an enforced sandbox,
    /// mirroring `daemon::managed_routes::SessionSummary::sandbox_not_enforcing`.
    /// `None` when tm found no reason it would not enforce (Claude Code's
    /// runtime start is not visible to tm), or from an older daemon.
    /// Test: `ls_row_says_a_worker_sandbox_is_not_enforcing_14843`.
    #[serde(default)]
    pub sandbox_not_enforcing: Option<String>,
    /// The record's fleet role (#8942), mirroring
    /// `daemon::managed_routes::SessionSummary::kind`. `None` from a
    /// pre-#8942 daemon, which never sends it.
    /// Test: `managed_session_summary_carries_the_kind`.
    #[serde(default)]
    pub kind: Option<crate::session_manager::SessionKind>,
    /// #10476: the managed session that spawned this one through the MCP
    /// bridge, mirroring `daemon::managed_routes::SessionSummary::parent_session_id`.
    /// `None` for a parentless session and from an older daemon.
    /// Test: `managed_summary_deserializes_with_and_without_parent`.
    #[serde(default)]
    pub parent_session_id: Option<String>,
    /// #14185: why the session's search index is not refreshed yet. `None` when
    /// it is, and from an older daemon.
    #[serde(default)]
    pub search_index_warning: Option<String>,
}

/// Wrapper for `GET /api/v1/sessions/managed` (the list endpoint).
///
/// Why: the list endpoint nests the sessions under a `sessions` key; a typed
/// wrapper deserializes it without an ad-hoc local struct at the call site.
/// What: mirrors `daemon::managed_routes::ListSessionsResponse`.
/// Test: `managed_list_response_deserializes`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedListResponse {
    /// All managed sessions as summaries.
    #[serde(default)]
    pub sessions: Vec<ManagedSessionSummary>,
    /// Set when the daemon served this list from its last-known in-memory set
    /// because it could not read `sessions.json` (#5007).
    ///
    /// Why: the list looks completely normal in that case — that is exactly why
    /// a wedged store went unnoticed. Every client that renders a listing has
    /// to be able to see the disclosure, so it rides on the shared response
    /// type rather than being re-derived per call site.
    /// What: `#[serde(default)]` keeps the client working against an older
    /// daemon that never sends the field.
    /// Test: `managed_list_response_carries_store_health_when_degraded`.
    #[serde(default)]
    pub store_health: Option<ManagedStoreHealth>,
}

/// The `store_health` disclosure on a degraded list response (#5007).
///
/// Why: see [`ManagedListResponse::store_health`].
/// What: mirrors `daemon::managed_routes::StoreHealthPayload`.
/// Test: `managed_list_response_carries_store_health_when_degraded`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedStoreHealth {
    /// The daemon's rendered store error.
    #[serde(default)]
    pub message: String,
    /// Whether the store file is corrupt rather than transiently unreadable.
    #[serde(default)]
    pub corrupt: bool,
    /// RFC3339 timestamp of the observation.
    #[serde(default)]
    pub observed_at: String,
}

/// Response body for `POST /api/v1/sessions/managed/{id}/decommission` (#5899).
///
/// Why: the daemon answers a decommission with a session summary PLUS its verdict
/// on the workspace directory — decommission deletes it only when tm provisioned
/// it and the deletion actually succeeded. The client used to decode that body
/// into [`ManagedSessionSummary`], which has no field for the verdict, so serde
/// dropped `workspace_removed` and `workspace_path_was` without a word and every
/// `tm session decommission` printed "workspace removed" — including for
/// worktrees still on disk (#5899, a reintroduction of #1787). A purpose-built
/// response type is the structural fix: each field the daemon sends has somewhere
/// to land, and [`Self::unrecognized`] catches the ones this client does not model
/// yet, so the NEXT field added daemon-side cannot vanish the same way.
/// What: mirrors `daemon::managed_routes::DecommissionResponse` field-for-field —
/// the flattened summary, the `workspace_removed` verdict, the pre-tombstone
/// `workspace_path_was` hint, and a catch-all for unmodelled keys.
/// Test: `decommission_outcome_round_trips_daemon_response`,
/// `decommission_outcome_keeps_unmodelled_daemon_fields`.
#[derive(Debug, Clone, Deserialize)]
// #7660 owner ruling 2026-09-24: a later field is not a semver break.
#[non_exhaustive]
pub struct ManagedDecommissionOutcome {
    /// The post-tombstone session summary (`state = decommissioned`,
    /// `workspace_path = None`).
    #[serde(flatten)]
    pub summary: ManagedSessionSummary,
    /// Whether the daemon actually removed the workspace directory from disk.
    ///
    /// `Some(true)` — tm owned the workspace and deleted it.
    /// `Some(false)` — nothing was deleted: the workspace was not tm's to remove,
    /// the worktree held unsaved work, the removal failed, or the caller passed
    /// `?record_only=true`.
    /// `None` — the daemon reported no verdict (it predates the field). A caller
    /// must render that as unknown; reading it as either outcome is the #5899 bug
    /// in a new spelling.
    #[serde(default)]
    pub workspace_removed: Option<bool>,
    /// The workspace path as of just before the tombstone cleared it, for a
    /// tm-owned workspace. The CLI uses it to locate the base git repo and run
    /// `git worktree prune`; `None` for adopted/local-path sessions.
    #[serde(default)]
    pub workspace_path_was: Option<String>,
    /// #7660: why the daemon kept a workspace — a tm tree it declined to
    /// remove, or, under `--force`, a workspace tm never removes (such as a
    /// main checkout). `Some` means the decommission declined, and the CLI
    /// exits non-zero.
    #[serde(default)]
    pub workspace_kept_reason: Option<String>,
    /// #7660: why a plain decommission kept a workspace tm never removes;
    /// informational, never a failure.
    #[serde(default)]
    pub workspace_kept_by_design: Option<String>,
    /// Every response key this client does not model yet.
    ///
    /// Why: an unmodelled key is the exact shape of #5899 — the daemon sends
    /// information and the client discards it silently. Collecting the leftovers
    /// keeps them observable (the executor logs the key names) and lets a test
    /// prove nothing is dropped.
    /// What: the flattened remainder after the named fields and `summary` claim
    /// theirs; empty against a daemon this client fully models.
    /// Test: `decommission_outcome_keeps_unmodelled_daemon_fields`.
    #[serde(flatten)]
    pub unrecognized: std::collections::BTreeMap<String, serde_json::Value>,
}

/// Request body for `POST /api/v1/sessions/managed` (spawn).
///
/// Why: spawning a managed session requires the repo, ref, and task; an optional
/// name hint and runtime selector tune the tmux name and backend.
/// What: mirrors `daemon::managed_routes::SpawnRequest`; `git_ref` serializes as
/// `ref` to match the daemon's `#[serde(rename = "ref")]`.
/// Test: `managed_spawn_request_serializes`.
#[derive(Debug, Clone, Serialize)]
pub struct ManagedSpawnRequest {
    /// Absolute path to an EXISTING local directory the session runs in (ADR-0055).
    pub repo_url: String,
    /// Git branch or ref to check out (wire key `ref`).
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// Human-readable task description for the session.
    pub task: String,
    /// Optional name hint overriding the auto-generated tmux session name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_hint: Option<String>,
    /// Optional runtime selector (`"claude-code"` | `"tcode"` | `"tcode-micro"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Optional turnkey-injection control (#1903/#1299): `Some(false)` requests
    /// the legacy metadata-only spawn (the daemon otherwise auto-injects the
    /// task once the runtime is ready). Absent → the daemon default (inject).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inject_task: Option<bool>,
    /// Optional Deliverable id to bind this session to (DOC-35 §10.6, #2379).
    /// Absent → no link, the common case; the CLI omits the field entirely
    /// when `--deliverable` was not passed (same additive wire pattern
    /// `inject_task` established in #2361).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deliverable_id: Option<String>,
    /// Force-new control (#2450): `true` requests a FRESH session even when a
    /// live in-project session for the same project exists (the explicit `tm
    /// session new`/`session start` verbs). Omitted from the wire when `false`
    /// so the daemon's `#[serde(default)]` reconnect default (#1707) applies —
    /// keeping the request byte-identical to the pre-#2450 shape for every
    /// non-forcing caller.
    #[serde(skip_serializing_if = "is_false")]
    pub force_new: bool,
    /// #12077: this client's Claude Code sandbox opt-in (`TM_CLAUDE_SANDBOX=1`).
    /// Omitted when `false`, so a default request is byte-identical to before.
    #[serde(skip_serializing_if = "is_false")]
    pub claude_sandbox: bool,
    /// #14699: the scope kind tm records at spawn, `"pm"` or `"worker"`.
    /// Omitted when `None`, so a default request is byte-identical to before
    /// and the daemon records `pm`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_kind: Option<String>,
}

/// Whether a bool is `false` — the `skip_serializing_if` predicate that omits a
/// defaulted `force_new` from the spawn request wire (#2450).
///
/// Why: `serde`'s `skip_serializing_if` needs a `fn(&T) -> bool`; there is no
/// built-in for "skip when false" (`std::ops::Not::not` takes `bool` by value,
/// not `&bool`), so this tiny predicate provides it.
/// What: returns `!*v`.
/// Test: exercised by `managed_spawn_request_serializes` (bare case omits it).
fn is_false(v: &bool) -> bool {
    !*v
}

/// Response body for `POST /api/v1/sessions/managed` (spawn).
///
/// Why: the caller needs the new session's identity, state, runtime, and attach
/// command immediately after spawn.
/// What: mirrors `daemon::managed_routes::SpawnResponse`.
/// Test: `managed_spawn_response_deserializes`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedSpawnResponse {
    /// Managed session id (UUID string).
    pub id: String,
    /// tmux session name.
    pub name: String,
    /// Provisioned workspace path, if any.
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// Repository URL the session was provisioned from.
    #[serde(default)]
    pub repo_url: Option<String>,
    /// Git branch or ref checked out.
    #[serde(default)]
    pub branch: Option<String>,
    /// Current lifecycle state.
    pub state: String,
    /// Creation timestamp (RFC 3339), `None` when the daemon omits it.
    #[serde(default)]
    pub created_at: Option<String>,
    /// tmux attach command string.
    #[serde(default)]
    pub attach_cmd: String,
    /// Runtime backend hosting the session (`"claude-code"` | `"tcode"` | `"tcode-micro"`).
    #[serde(default)]
    pub runtime: String,
    /// #14185: why the session's search index is not refreshed yet. `None` when
    /// it is, and from an older daemon.
    #[serde(default)]
    pub search_index_warning: Option<String>,
}

/// Request body for `POST /api/v1/sessions/managed/adopt` (#1433).
///
/// Why: adopting an EXISTING tmux session connects the managed surface to a pane
/// the operator already has. The pane's provenance is unknown to the daemon, so
/// `cwd` is REQUIRED; `task`/`runtime` are optional.
/// What: mirrors `daemon::managed_routes::AdoptExistingRequest` field-for-field.
/// Test: `managed_adopt_request_serializes` in `tests.rs`.
#[derive(Debug, Clone, Serialize)]
pub struct ManagedAdoptRequest {
    /// The live tmux session name to adopt (any name; need not be `tm-`/`tmpm-`).
    pub tmux_name: String,
    /// Working directory the adopted session runs in (required).
    pub cwd: String,
    /// Optional human-readable task description (empty/absent allowed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Optional runtime selector (`"claude-code"` | `"tcode"` | `"tcode-micro"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

/// Response body for `POST /api/v1/sessions/managed/adopt` (201 Created, #1433).
///
/// Why: the caller needs the new managed record's identity, state, runtime, and
/// attach command immediately after adoption.
/// What: mirrors `daemon::managed_routes::AdoptExistingResponse`.
/// Test: `managed_adopt_response_deserializes` in `tests.rs`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedAdoptResponse {
    /// Managed session id (UUID string).
    pub id: String,
    /// tmux session name that was adopted.
    pub name: String,
    /// Current lifecycle state (`active` immediately after adoption).
    pub state: String,
    /// Working directory the adopted session runs in.
    #[serde(default)]
    pub cwd: String,
    /// Runtime backend hosting the session (`"claude-code"` | `"tcode"` | `"tcode-micro"`).
    #[serde(default)]
    pub runtime: String,
    /// tmux attach command string.
    #[serde(default)]
    pub attach_cmd: String,
}

/// Request body for `POST /api/v1/sessions/managed/{id}/send`.
///
/// Why: inject operator/agent text into a session's tmux pane.
/// What: mirrors `daemon::managed_routes::SendInputRequest`.
/// Test: `managed_send_request_serializes`.
#[derive(Debug, Clone, Serialize)]
pub struct ManagedSendInputRequest {
    /// Text to inject into the session's tmux pane.
    pub text: String,
    /// #12897: `relay` or `owner`; the daemon checks only a relay.
    pub origin: crate::client::command::SendAs,
}

/// Response body for `POST /api/v1/sessions/managed/{id}/send`.
///
/// Why: confirm the inject succeeded without echoing the full record.
/// What: mirrors `daemon::managed_routes::SendInputResponse`.
/// Test: `managed_send_response_deserializes`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedSendInputResponse {
    /// True when the text was injected.
    pub sent: bool,
    /// tmux session name the text was sent to.
    #[serde(default)]
    pub tmux_name: String,
    /// #12897: set when a relay with no `Task: <id>` was sent in warn mode.
    #[serde(default)]
    pub warning: Option<String>,
}

/// Request body for `POST /api/v1/sessions/managed/{id}/answer`.
///
/// Why: inject an answer to a pending decision the harness is blocked on.
/// What: mirrors `daemon::managed_routes::AnswerRequest`.
/// Test: `managed_answer_request_serializes`.
#[derive(Debug, Clone, Serialize)]
pub struct ManagedAnswerRequest {
    /// The answer text to inject for the pending decision.
    pub answer: String,
}

/// Response body for `POST /api/v1/sessions/managed/{id}/answer`.
///
/// Why: confirm the answer was injected.
/// What: mirrors `daemon::managed_routes::AnswerResponse`.
/// Test: `managed_answer_response_deserializes`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedAnswerResponse {
    /// True when the answer was injected.
    pub injected: bool,
    /// tmux session name the answer was sent to.
    #[serde(default)]
    pub tmux_name: String,
}

/// Response body for `GET /api/v1/sessions/managed/{id}/attach-cmd`.
///
/// Why: the operator needs the exact tmux command to attach to the pane.
/// What: mirrors `daemon::managed_routes::AttachCmdResponse`.
/// Test: `managed_attach_cmd_response_deserializes`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedAttachCmdResponse {
    /// tmux attach command string.
    pub attach_cmd: String,
}

/// Response body for `GET /api/v1/sessions/managed/{id}/activity`.
///
/// Why: surface a session's full activity picture without attaching and without
/// requiring an LLM key — the raw pane and structured lifecycle fields are always
/// present; the LLM overlay is populated only when a classifier ran.
/// What: mirrors `daemon::managed_routes::ActivityResponse` field-for-field.
/// Test: `managed_activity_response_deserializes`.
#[derive(Debug, Clone, Deserialize)]
pub struct ManagedActivityResponse {
    /// Raw pane content (last 60 lines, or stop-time scrollback when stale).
    pub raw_pane: String,
    /// Whether the tmux runtime session is currently alive.
    pub runtime_active: bool,
    /// True when `raw_pane` was served from the persisted stop-time scrollback
    /// snapshot rather than a live capture (#1840). Absent on old daemon responses.
    #[serde(default)]
    pub pane_stale: bool,
    /// Activity state from LLM classification, or `"unknown"`.
    pub state: String,
    /// Human-readable summary of what the session is doing.
    pub summary: String,
    /// Confidence of the classification (0.0–1.0); 0.0 when no classifier ran.
    pub confidence: f32,
    /// True when the verdict was served from the content-hash cache.
    pub cache_hit: bool,
    /// Input token count for this check (0 on cache hit or no classifier).
    pub input_tokens: u32,
    /// Output token count for this check (0 on cache hit or no classifier).
    pub output_tokens: u32,
    /// Latency in milliseconds for this check.
    pub latency_ms: u64,
    /// Cumulative input tokens across all checks for this session.
    pub total_input_tokens: u64,
    /// Cumulative output tokens across all checks for this session.
    pub total_output_tokens: u64,
    /// LLM classification result, `None` when no classifier ran.
    #[serde(default)]
    pub classification: Option<String>,
    /// A pending decision question, if surfaced.
    #[serde(default)]
    pub pending_decision: Option<String>,
    /// Proposed default answer to the pending decision.
    #[serde(default)]
    pub proposed_default: Option<String>,
    /// #8407: the pane's input box, `None` when unreadable or an older daemon.
    #[serde(default)]
    pub input_box: Option<crate::core::input_box::InputBox>,
}

/// Per-project session group from `GET /api/v1/sessions/managed/fleet`.
///
/// Why: the fleet-by-project endpoint groups sessions by registered project so
/// the client view layer (Telegram, TUI) can render per-project sections without
/// re-implementing the grouping logic.
/// What: mirrors `daemon::managed_routes::FleetProjectGroup` field-for-field.
/// Test: `managed_fleet_response_deserializes` in `tests.rs`.
#[derive(Debug, Clone, Deserialize)]
pub struct FleetProjectGroupWire {
    /// Registered project name.
    pub project_name: String,
    /// Repository URL for the project.
    pub repo_url: String,
    /// Sessions bound to this project (may be empty).
    #[serde(default)]
    pub sessions: Vec<ManagedSessionSummary>,
    /// Whether the project is decommissioned (#10988); absent from an older
    /// daemon, which reads as active.
    #[serde(default)]
    pub decommissioned: bool,
}

/// Response body for `GET /api/v1/sessions/managed/fleet`.
///
/// Why: a typed wrapper so the client deserializes the `projects` key without
/// an ad-hoc local struct.
/// What: mirrors `daemon::managed_routes::FleetByProjectResponse`.
/// Test: `managed_fleet_response_deserializes` in `tests.rs`.
#[derive(Debug, Clone, Deserialize)]
pub struct FleetByProjectWireResponse {
    /// Per-project session groups.
    #[serde(default)]
    pub projects: Vec<FleetProjectGroupWire>,
}

/// The daemon's `GET /health` snapshot.
///
/// Why: the `health` verb reports the daemon's liveness word and the
/// catalog-freshness flags (HR-3 / DOC-17) in one typed shape, rather than the
/// bare boolean [`super::DaemonClient::is_healthy`] returns. Mirroring the
/// daemon's `HealthResponse` field names keeps the wire contract type-checked.
/// What: `status` is the overall health word, `alive` the liveness bool; `catalog_stale` is true
/// when deployed agents/skills drift from the synced catalog; `catalog_unknown`
/// is true when the catalog has never been synced; `version` is the running
/// daemon's build version (issue #2332). All non-`status` fields default so an
/// older daemon that returns only `status` still parses.
/// Test: `health_snapshot_deserializes` in `tests.rs`.
#[derive(Debug, Clone, Deserialize)]
pub struct HealthSnapshot {
    /// Overall health word: `"ok"`, or `"degraded"` when `degraded` is
    /// non-empty. Not liveness — read [`Self::alive`].
    pub status: String,
    /// Whether the daemon process answered; mirrors
    /// `daemon::api::types::HealthResponse::alive`.
    ///
    /// Why: `status` is `"degraded"` while trusty-memory or trusty-search is
    /// down, so it no longer answers "is the daemon up".
    /// What: defaults to `true` when absent, because a response that parsed
    /// came from a live daemon (an older daemon omits the field).
    /// Test: `health_snapshot_alive_defaults_true`.
    #[serde(default = "default_alive")]
    pub alive: bool,
    /// True when deployed content drifts from the synced catalog (HR-3).
    #[serde(default)]
    pub catalog_stale: bool,
    /// True when the catalog has never been synced (nothing to compare).
    #[serde(default)]
    pub catalog_unknown: bool,
    /// The running daemon's build version (`CARGO_PKG_VERSION`), issue #2332.
    ///
    /// Why: `tm doctor`'s stale-daemon check needs to compare the daemon's
    /// actual running build against the freshly-installed `tm` binary that is
    /// executing `doctor` itself.
    /// What: empty string when the daemon predates this field (an older
    /// daemon's `/health` response omits `version` entirely, and
    /// `#[serde(default)]` fills the gap) — the staleness check treats an
    /// empty string as "unknown build, recommend a restart" rather than
    /// failing to parse.
    /// Test: `health_snapshot_deserializes`.
    #[serde(default)]
    pub version: String,
    /// The running daemon's build id (issues #7822, #7873).
    ///
    /// Why: [`Self::version`] is a release label, so two different builds of the
    /// same version are indistinguishable through it — and a daemon that
    /// outlives a merge is exactly that case. `tm doctor` compares this against
    /// the id compiled into the binary IT is running.
    /// What: mirrors `daemon::api::types::HealthResponse::build_id`; `""` when
    /// the responding daemon predates the field, which the staleness check
    /// reports as "cannot tell" rather than as a match.
    /// Test: `health_snapshot_build_id_is_empty_when_absent`.
    #[serde(default)]
    pub build_id: String,
    /// Whether the daemon that answered reports itself launchd-supervised
    /// (issue #2486; surfaced to `tm doctor` for #4230).
    ///
    /// Why: `status: "ok"` is not evidence that the SUPERVISED daemon is the one
    /// serving. In #4230 an orphaned 1.0.2 daemon answered `/health` 200 on
    /// :7880 for two days while launchd's `com.trusty.mpm` reported `not
    /// running`, so a fresh install verified green against a binary it had just
    /// replaced. The daemon already computes and publishes this flag; nothing
    /// client-side consumed it, which is why the substitution stayed silent.
    ///
    /// `Option<bool>`, not `bool` with a `true` default (#4230 review): a default
    /// silently converts "this daemon cannot tell me" into "this daemon is fine",
    /// which is a two-state answer to a three-state question. `None` must reach
    /// the verdict so it can report `Unknown` instead of a pass.
    /// What: mirrors `daemon::api::types::HealthResponse::supervised`; `None` when
    /// the responding daemon's `/health` predates the field.
    /// Test: `health_snapshot_deserializes`,
    /// `health_snapshot_supervised_is_none_when_absent`.
    #[serde(default)]
    pub supervised: Option<bool>,
    /// OS process id of the daemon that answered (issue #4230).
    ///
    /// Why: the authoritative half of the orphan check — compared against the PID
    /// launchd reports for the registered daemon label. `supervised` alone is a
    /// self-report — and on any binary predating #4469, a heuristic whose
    /// `getppid() == 1` prong reads `true` for a real orphan. A PID comparison
    /// against launchd cannot be fooled either way.
    /// What: mirrors `daemon::api::types::HealthResponse::pid`; `None` when the
    /// responding daemon predates the field, which yields `Unknown` rather than a
    /// pass.
    /// Test: `health_snapshot_deserializes`, `health_snapshot_pid_is_none_when_absent`.
    #[serde(default)]
    pub pid: Option<u32>,
    /// Whether the responding daemon was deliberately started with
    /// `tm daemon --force` (issue #4230).
    ///
    /// Why: distinguishes a deliberate unsupervised run from an unwanted orphan,
    /// so `tm doctor` does not fire a hard `Fail` on the escape hatch its own
    /// remediation recommends.
    /// What: mirrors `daemon::api::types::HealthResponse::unsupervised_forced`;
    /// `false` when absent (conservative — an unexplained unsupervised daemon is
    /// treated as an orphan).
    /// Test: `health_snapshot_deserializes`.
    #[serde(default)]
    pub unsupervised_forced: bool,
    /// Background work the responding daemon has suspended, and why (#8058).
    ///
    /// Why: a green `status` describes the HTTP surface, not the periodic work
    /// behind it. The pr-cleanup sweep parks itself after repeated `gh`
    /// authentication failures, and a client that cannot read that reports a
    /// healthy daemon whose cleanup has silently stopped.
    /// What: mirrors `daemon::api::types::HealthResponse::degraded`; empty both
    /// when nothing is suspended and when the daemon predates the field.
    /// Test: `health_snapshot_degraded_defaults_to_empty`.
    #[serde(default)]
    pub degraded: Vec<String>,
    /// The daemon's THREE-STATE launchd answer (issue #4469).
    ///
    /// Why: `supervised` is a bool and cannot say "launchd could not be asked".
    /// Reading an unanswerable probe as `Some(false)` makes the orphan check
    /// escalate to a hard `Fail` prescribing `kill -TERM` against a daemon whose
    /// state is simply unknown — the round-1 #4230 error inverted.
    /// What: mirrors `daemon::api::types::HealthResponse::launchd_supervision`;
    /// `""` when the responding daemon predates the field, which callers treat
    /// as "no three-state signal" and fall back to `supervised`.
    /// Test: `health_snapshot_deserializes`,
    /// `health_snapshot_launchd_supervision_defaults_to_empty`.
    #[serde(default)]
    pub launchd_supervision: String,
    /// Live delegation records of unbound sessions waiting for the 6 h stale
    /// (#9007).
    ///
    /// Why: the `tm doctor` row for #9007; the records live in the daemon's
    /// memory only.
    /// What: mirrors `daemon::api::types::HealthResponse::unbound_delegations`;
    /// `None` when the responding daemon predates the field.
    /// Test: `health_snapshot_unbound_delegations_is_none_when_absent`.
    #[serde(default)]
    pub unbound_delegations: Option<usize>,
    /// Why the count could not be taken (#9007); mirrors
    /// `HealthResponse::unbound_delegations_error`.
    /// Test: `health_snapshot_unbound_delegations_is_none_when_absent`.
    #[serde(default)]
    pub unbound_delegations_error: Option<String>,
}

/// Default for [`HealthSnapshot::alive`]: a parsed answer means a live daemon.
fn default_alive() -> bool {
    true
}
