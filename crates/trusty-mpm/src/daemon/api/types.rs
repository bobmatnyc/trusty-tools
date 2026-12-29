//! Typed HTTP API response bodies.
//!
//! Why: handlers previously returned `Json<serde_json::Value>` built by
//! `json!` macros, so the response shape was only checked at runtime by a
//! large suite of string-indexing contract tests. Naming each response as a
//! `#[derive(Serialize, Deserialize)]` struct moves that contract to the type
//! system — a misnamed or missing field is now a compile error.
//! What: one struct per HTTP endpoint that returns a JSON object, mirroring the
//! exact field names the `json!` macros produced so the wire format is
//! unchanged.
//! Test: `cargo test -p trusty-mpm-daemon` drives the handlers and reads typed
//! fields directly; `cargo check` proves the structs match the handler bodies.

use serde::{Deserialize, Serialize};

use crate::core::circuit::CircuitBreaker;
use crate::core::claude_config::{ClaudeConfig, ConfigRecommendation, DeploymentProfile};
use crate::core::external_session::ExternalSession;
use crate::core::hook::{HookEvent, HookEventRecord};
use crate::core::session::Session;

use crate::daemon::optimizer::OptimizerConfig;
use crate::daemon::tmux::{AdoptedSession, SessionSnapshot};

/// Response of `GET /health`.
///
/// Why: HR-3 / DOC-17 requires the daemon to SURFACE catalog staleness so the
/// TUI can show an indicator and the operator can decide to rebuild. The probe
/// carries liveness in `alive`, overall health in `status`, and the
/// cheap, offline catalog-staleness signal computed from the already-synced
/// catalog checkout vs the deployed checksum manifests — it never blocks on a
/// network pull.
/// What: `status` is the overall health word; `catalog_stale` is true when deployed
/// content drifts from the synced catalog; `catalog_unknown` is true when the
/// catalog has never been synced (distinct from "fresh"); `catalog_changes` is a
/// small human summary of WHAT changed (empty unless stale); `supervised`
/// carries the #2486 restart-race signal (see the field's own doc comment).
/// Test: `health_reports_catalog_unknown_without_catalog`,
/// `health_reports_ok_status`, `health_response_serializes_supervised_field`.
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct HealthResponse {
    /// Overall health word: `"ok"`, or `"degraded"` when [`Self::degraded`]
    /// is non-empty (a parked subsystem, or trusty-memory / trusty-search not
    /// answering). Not a liveness signal — read [`Self::alive`] for that.
    pub status: String,
    /// Whether the daemon process answered — the liveness signal.
    ///
    /// Why: `status` turns `"degraded"` when a dependency is down, and a
    /// restart wait or supervisor that read `status == "ok"` as "the process is
    /// up" would then bounce a live daemon for another daemon's outage.
    /// What: always `true` in a response (an answer is liveness). The serde
    /// default is `true` too, so a client reading an older daemon that omits
    /// the field still sees it as alive.
    /// Test: `both_up_reports_ok`, `health_snapshot_alive_defaults_true`.
    #[serde(default = "default_alive")]
    pub alive: bool,
    /// True when deployed agents/skills drift from the synced catalog (HR-3).
    pub catalog_stale: bool,
    /// True when the catalog has never been synced (nothing to compare).
    pub catalog_unknown: bool,
    /// Short human summary of changed artifacts (empty unless `catalog_stale`).
    pub catalog_changes: Vec<String>,
    /// Whether this daemon process is safely supervised (issue #2486).
    ///
    /// Why: a green `/health` alone is NOT sufficient evidence that launchd
    /// won a `bootout → cargo install → bootstrap` restart — a stdio bridge
    /// racing the restart can auto-spawn an ORPHAN daemon (PPID pointing at
    /// the client chain, not launchd) that answers `/health` 200 but lacks the
    /// plist's `EnvironmentVariables` (`TELEGRAM_BOT_TOKEN`,
    /// `OPENROUTER_API_KEY`) and runs with `cwd=$HOME`. Operators and tooling
    /// verifying a restart must check this flag, not just the HTTP status.
    /// What: `true` when either (a) this process is itself launchd-supervised,
    /// or (b) no trusty-mpm launchd unit is registered on this host at all (a
    /// bare dev-run daemon with no plist is not hazardous). `false` only in
    /// the hazardous state: a launchd unit IS registered but this process was
    /// NOT launched by launchd — the #2486 orphan-daemon signature. Computed
    /// once at daemon startup by `commands::launchd_probe::compute_supervised`.
    /// Test: `health_response_serializes_supervised_field`;
    /// `compute_supervised_*` in `commands::launchd_probe::tests`.
    #[serde(default = "default_supervised")]
    pub supervised: bool,
    /// The THREE-STATE launchd answer behind [`Self::supervised`] (issue #4469).
    ///
    /// Why: `supervised` is a bool, so it cannot say "launchd could not be
    /// asked". #4469 replaced the env-var heuristic with an authoritative
    /// `launchctl` query that legitimately returns UNKNOWN (launchctl missing,
    /// non-zero exit, timed out, unrecognised output) — and collapsing that into
    /// `supervised: false` is not merely lossy, it is DANGEROUS: `tm doctor`'s
    /// orphan verdict escalates `supervised == Some(false)` plus a down launchd
    /// job to a hard `Fail` recommending `kill -TERM`, so an unanswerable probe
    /// would prescribe killing a healthy daemon. Publishing the third state lets
    /// the client fall back to "cannot tell" instead.
    /// What: `"supervised"`, `"not_supervised"`, or `"unknown"` — the
    /// [`trusty_common::supervision::LaunchdSupervision`] discriminant observed
    /// at startup. `#[serde(default)]` yields `""` for a daemon that predates
    /// the field, which clients treat as "no three-state signal available".
    /// Test: `health_response_serializes_launchd_supervision_field`.
    #[serde(default)]
    pub launchd_supervision: String,
    /// This running daemon process's build version (issue #2332).
    ///
    /// Why: the #2332 incident traced a 46.8h-stale daemon only by
    /// correlating tmux timestamps against stderr log lines by hand — nothing
    /// in `/health` or the startup banner identified WHICH build was actually
    /// serving. Surfacing `CARGO_PKG_VERSION` here lets `tm doctor` (and any
    /// operator) compare the running daemon against the installed `tm`
    /// binary's own version and flag drift.
    /// What: `env!("CARGO_PKG_VERSION")` of the daemon binary, set once at
    /// `/health` handler time (it is a compile-time constant, so it never
    /// changes across the process's lifetime). `#[serde(default)]` keeps an
    /// older client parsing a newer daemon's response tolerant of the field,
    /// and — the case that matters here — keeps a newer client parsing an
    /// OLDER daemon's response (one built before this field existed)
    /// tolerant too: it deserializes to `""`, which the staleness check
    /// treats as "daemon predates version reporting — restart it".
    /// Test: `health_response_serializes_version_field`.
    #[serde(default)]
    pub version: String,
    /// Id of the build this daemon process is running (#7822, #7873).
    ///
    /// Why: [`Self::version`] alone let a stale daemon read as current. Semver
    /// is a RELEASE label, so a daemon started before a same-version merge
    /// reports exactly what the freshly installed binary reports — which on
    /// 2026-09-13 let a 1.5.36 daemon serve the pre-#7789 settings writer while
    /// `tm doctor` called it a match.
    /// What: [`crate::core::build_identity::build_id`], recorded at startup by
    /// `daemon_run::run_daemon` on
    /// [`crate::daemon::DaemonState::set_build_identity`]. #7873 made it a
    /// compile-time id rather than a stat of the daemon's own file, so the
    /// value matches what the sibling `tm` bin of the same `cargo install`
    /// carries. The field NAME and wire type are unchanged.
    /// `#[serde(default)]` → `""` for a daemon predating the field, which the
    /// client reports as "cannot tell", never as a pass.
    /// Test: `health_response_serializes_build_id_field`.
    #[serde(default)]
    pub build_id: String,
    /// OS process id of the daemon that answered this request (issue #4230).
    ///
    /// Why: `supervised` is computed from
    /// [`trusty_common::update::is_launchd_supervised`], which until #4469 was a
    /// heuristic with a `getppid() == 1` fallback prong — so an orphan whose parent
    /// exited before the startup probe self-reports `supervised: true`. A
    /// self-report cannot be the only input to an orphan detector. This field is
    /// the identity half of an AUTHORITATIVE check: `tm doctor` compares it
    /// against the PID launchd says it runs for the daemon's registered label,
    /// which is exactly what the runbook tells a human to do.
    /// What: `std::process::id()` at handler time. Absent from an older daemon's
    /// response, which the client models as `Option<u32>` → `None` → `Unknown`
    /// rather than a pass.
    /// Test: `health_response_serializes_pid_field`.
    ///
    /// `#[serde(default)]` (#4230 review round 2, LOW) matches every other field
    /// added here: `HealthResponse` derives `Deserialize` as well as `Serialize`,
    /// so anything deserializing an OLDER daemon's `/health` — which omits `pid`
    /// entirely — would otherwise get a hard parse error instead of a zero.
    #[serde(default)]
    pub pid: u32,
    /// Whether this daemon was deliberately started unsupervised via
    /// `tm daemon --force` (issue #4230).
    ///
    /// Why: without this, `tm doctor` calls a deliberate `--force` run an ORPHAN
    /// and tells the operator to kill it — while both of #4230's own refusal
    /// messages recommend `--force` as the opt-in. A check that fires on the
    /// escape hatch it recommends trains operators to ignore it.
    /// What: `true` only when the operator passed `--force`. `#[serde(default)]`
    /// → `false` for an older daemon, which is the conservative reading (treat an
    /// unexplained unsupervised daemon as an orphan).
    /// Test: `health_response_serializes_forced_field`.
    #[serde(default)]
    pub unsupervised_forced: bool,
    /// Background work this daemon has suspended, and why (issue #8058).
    ///
    /// Why: `status: "ok"` describes the HTTP surface, not the daemon's
    /// periodic work. In #8058 `core::pr_cleanup::sweep` retried `gh pr view`
    /// against a host with no credential on every tick, for every pending pull
    /// request, and the resulting process churn was the only visible symptom —
    /// `/health` said `ok` throughout, so nothing named the sweep. A daemon that
    /// has deliberately parked a subsystem has to say so, or the backoff that
    /// stops the loop also hides it.
    /// What: one operator-facing sentence per suspended subsystem, each naming
    /// the reason and the remedy. EMPTY is the healthy state — the field is a
    /// list rather than a flag so a second subsystem needs no new field.
    /// `#[serde(default)]` → empty for a daemon predating it.
    /// Test: `health_publishes_no_degraded_subsystem_when_idle`.
    #[serde(default)]
    pub degraded: Vec<String>,
    /// trusty-memory / trusty-search with no current probe answer (PR-B2).
    ///
    /// Why: a refresh still in flight is not an outage; a reader must tell it
    /// from down or timeout, so it is kept out of [`Self::degraded`].
    /// What: `"<service>: pending"` entries; never changes `status`. Empty
    /// for a daemon predating the field.
    /// Test: `no_finished_probe_reads_pending_not_ok`.
    #[serde(default)]
    pub pending: Vec<String>,
    /// Live delegation records of unbound sessions still waiting for the 6 h
    /// stale (#9007).
    ///
    /// Why: #8980 made SessionEnd staling fail closed, so an unbound session's
    /// records wait for the age-based sweep; the owner accepted that on
    /// condition `tm doctor` shows it. The records live only in this daemon's
    /// memory, so `/health` is the one place a daemonless `tm doctor` can read
    /// them.
    /// What: the count; `None` when it cannot be taken (see
    /// [`Self::unbound_delegations_error`]) and for a daemon predating the
    /// field. The row reports `None` as unknown, never as zero.
    /// Test: `health_reports_the_unbound_delegation_count_9007`.
    #[serde(default)]
    pub unbound_delegations: Option<usize>,
    /// Why [`Self::unbound_delegations`] could not be taken, e.g. a sealed
    /// session-claude registry (#9007).
    /// Test: `health_reports_the_unbound_delegation_count_9007`.
    #[serde(default)]
    pub unbound_delegations_error: Option<String>,
}

/// Default for [`HealthResponse::supervised`] on deserialize — matches the
/// "safe" default so an older daemon response missing the field never reads
/// as hazardous.
fn default_supervised() -> bool {
    true
}

/// Default for [`HealthResponse::alive`]: a response that parsed came from a
/// live daemon.
fn default_alive() -> bool {
    true
}

/// Response of `GET /sessions`.
#[derive(Debug, Serialize, Deserialize)]
pub struct SessionsResponse {
    /// Snapshot of managed sessions.
    pub sessions: Vec<Session>,
}

/// Response of `GET /events` and `GET /sessions/{id}/events`.
#[derive(Debug, Serialize, Deserialize)]
pub struct EventsResponse {
    /// Recent hook events.
    pub events: Vec<HookEventRecord>,
}

/// Response of `GET /events/daemon/poll`: events the daemon itself emitted,
/// such as the PR watch's `ci_transition` (#12049).
#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonEventsResponse {
    /// Oldest first.
    pub events: Vec<trusty_common::control_bus::HarnessEvent>,
}

/// Response of `POST /sessions`.
#[derive(Debug, Serialize, Deserialize)]
pub struct RegisterSessionResponse {
    /// The new session's id.
    pub id: crate::core::session::SessionId,
    /// The session's friendly tmux name.
    pub name: String,
}

/// Response of `DELETE /sessions/{id}`.
#[derive(Debug, Serialize, Deserialize)]
pub struct RemoveSessionResponse {
    /// The id of the removed session.
    pub removed: String,
    /// Why a tmux session with the row's name was left running; absent when
    /// none was (#14627). The row is removed either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_left_running: Option<String>,
}

/// Response of `DELETE /sessions/dead`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ReapResponse {
    /// Number of dead sessions reaped (tmux session gone, entry removed).
    pub removed: usize,
    /// Number of alive tmux sessions marked `Stopped` because their `claude`
    /// process exited.
    #[serde(default)]
    pub stopped: usize,
}

/// Response of `PATCH /sessions/{id}/pid`.
#[derive(Debug, Serialize, Deserialize)]
pub struct SetPidResponse {
    /// The session id the PID was recorded on.
    pub session_id: String,
    /// The OS-level `claude` process PID now tracked for the session.
    pub pid: u32,
}

/// Body of `PATCH /sessions/{id}/name` (#11090).
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RenameSessionRequest {
    /// The requested tmux session name; validated and auto-suffixed as the
    /// managed rename does.
    pub name: String,
}

/// Response of `PATCH /sessions/{id}/name` (#11090).
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RenameSessionResponse {
    /// The renamed session's id.
    pub id: String,
    /// The name the daemon applied; may be an auto-suffixed form of the one
    /// requested.
    pub name: String,
}

/// Response of `POST /sessions/discover`.
///
/// Why: the auto-discovery endpoint reports how many tmux sessions running
/// Claude Code it newly registered, so a UI can tell the operator what changed.
/// What: the count plus the friendly names of the discovered sessions.
/// Test: `discover_sessions_returns_count` in `api_tests.rs`.
#[derive(Debug, Serialize, Deserialize)]
pub struct DiscoverResponse {
    /// Number of tmux sessions newly registered by the scan.
    pub discovered: usize,
    /// Friendly tmux names of the newly-registered sessions.
    pub sessions: Vec<String>,
    /// Why the scan did not run, when it did not (#5784).
    ///
    /// Omitted from the JSON when the scan ran, so an existing client sees the
    /// response shape it always saw; present with the gate's reason when this
    /// daemon was refused access to the tmux server and the host process
    /// table. Without it `{discovered: 0, sessions: []}` meant both "nothing
    /// to adopt" and "not allowed to look".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

/// Response of `POST /pair/reset`.
///
/// Why: clearing the pairing should give the caller an explicit acknowledgement.
/// What: a `reset` flag, always `true` on a successful call.
/// Test: `pair_reset_clears_pairing` in `api_tests.rs`.
#[derive(Debug, Serialize, Deserialize)]
pub struct PairResetResponse {
    /// Always `true` — the pairing was cleared.
    pub reset: bool,
}

/// Response of `POST /sessions/{id}/pause`.
#[derive(Debug, Serialize, Deserialize)]
pub struct PauseResponse {
    /// Always `true` — the session is now paused.
    pub paused: bool,
    /// The resolved session id.
    pub session_id: String,
    /// The pause summary (operator note or auto-derived).
    pub summary: String,
}

/// Response of `POST /sessions/{id}/resume`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ResumeResponse {
    /// Always `true` — the session is now active.
    pub resumed: bool,
}

/// Response of `POST /sessions/{id}/command`.
#[derive(Debug, Serialize, Deserialize)]
pub struct CommandResponse {
    /// `true` when the command reached the session's pane (#10101).
    pub sent: bool,
    /// Why the command did not reach the pane; absent when `sent` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_error: Option<String>,
    /// Captured pane output (possibly compressed).
    pub output: String,
    /// Output size in bytes before compression.
    pub original_bytes: usize,
    /// Output size in bytes after compression.
    pub compressed_bytes: usize,
    /// Applied compression level label, or `null` when uncompressed.
    pub compress_level: Option<String>,
}

/// Response of `GET /sessions/{id}/output`.
#[derive(Debug, Serialize, Deserialize)]
pub struct OutputResponse {
    /// Captured pane output (possibly compressed).
    pub output: String,
    /// Number of trailing pane lines captured.
    pub lines: u32,
    /// Output size in bytes before compression.
    pub original_bytes: usize,
    /// Output size in bytes after compression.
    pub compressed_bytes: usize,
    /// Applied compression level label, or `null` when uncompressed.
    pub compress_level: Option<String>,
    /// #8407: the pane's input box — `empty`, `suggestion` (Claude Code's dim
    /// next-prompt text) or `typed` — or `null` when it could not be read.
    #[serde(default)]
    pub input_box: Option<crate::core::input_box::InputBox>,
}

/// Response of `GET /projects`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectsResponse {
    /// Registered projects.
    pub projects: Vec<crate::core::project::ProjectInfo>,
}

/// One discovered Claude Code project in [`DiscoverProjectsResponse`].
///
/// Why: `GET /projects/discover` reports projects mined from
/// `~/.claude/projects/`; each row needs the decoded path, how many sessions
/// were recorded, and when the project was last used.
/// What: the absolute project path, the `.jsonl` transcript count, and the
/// most-recent session time as an ISO-8601 string (`None` when the project has
/// no transcripts).
/// Test: `cargo test -p trusty-mpm-daemon` drives `discover_projects`.
#[derive(Debug, Serialize, Deserialize)]
pub struct DiscoveredProjectInfo {
    /// Absolute path to the project's working directory.
    pub path: String,
    /// Number of `.jsonl` session transcripts recorded for the project.
    pub session_count: usize,
    /// ISO-8601 timestamp of the most recent session, or `null` when none.
    pub last_session: Option<String>,
}

/// Response of `GET /projects/discover`.
#[derive(Debug, Serialize, Deserialize)]
pub struct DiscoverProjectsResponse {
    /// Projects discovered under `~/.claude/projects/`, newest-session first.
    pub projects: Vec<DiscoveredProjectInfo>,
}

/// One agent's circuit-breaker row in [`BreakersResponse`].
#[derive(Debug, Serialize, Deserialize)]
pub struct BreakerEntry {
    /// Agent name the breaker guards.
    pub agent: String,
    /// The breaker's current state.
    pub breaker: CircuitBreaker,
}

/// Response of `GET /breakers`.
#[derive(Debug, Serialize, Deserialize)]
pub struct BreakersResponse {
    /// Per-agent circuit-breaker states.
    pub breakers: Vec<BreakerEntry>,
}

/// Response of `POST /hooks`.
#[derive(Debug, Serialize, Deserialize)]
pub struct HookAcceptedResponse {
    /// The hook event that was accepted.
    pub accepted: HookEvent,
    /// #11674: on `SubagentStop`, the delegation's bound ledger task, for the
    /// hook's round-trip check. Absent on every other event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_binding: Option<crate::core::subagent_task_roundtrip::StopBinding>,
}

/// The overseer status block in [`OverseerResponse`].
#[derive(Debug, Serialize, Deserialize)]
pub struct OverseerStatus {
    /// Whether the overseer is enabled.
    pub enabled: bool,
    /// The active overseer strategy name.
    pub handler: String,
}

/// Response of `GET /overseer`.
#[derive(Debug, Serialize, Deserialize)]
pub struct OverseerResponse {
    /// The overseer configuration and status.
    pub overseer: OverseerStatus,
}

/// Response of `GET /optimizer`.
#[derive(Debug, Serialize, Deserialize)]
pub struct OptimizerResponse {
    /// The current token-use optimizer configuration.
    pub optimizer: OptimizerConfig,
    /// Human-readable note clarifying which sessions the configured level
    /// actually affects (observability history + proxied calls only — NOT
    /// native Claude Code sessions). Prevents `optimizer status` from reading
    /// as "compression on everywhere" (issue #1944). Defaulted on the wire so
    /// older clients deserialize without it.
    #[serde(default)]
    pub scope: String,
}

/// Response of `GET /tmux/sessions`.
#[derive(Debug, Serialize, Deserialize)]
pub struct TmuxSessionsResponse {
    /// All tmux sessions on the host with origin labels.
    pub sessions: Vec<ExternalSession>,
}

/// Response of `GET /tmux/sessions/{name}/snapshot`.
#[derive(Debug, Serialize, Deserialize)]
pub struct TmuxSnapshotResponse {
    /// The captured session snapshot.
    pub snapshot: SessionSnapshot,
}

/// Response of `POST /tmux/adopt`.
#[derive(Debug, Serialize, Deserialize)]
pub struct AdoptResponse {
    /// The adopted session's captured state.
    pub adopted: AdoptedSession,
}

/// Response of `GET /claude-config`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ClaudeConfigResponse {
    /// The merged Claude Code configuration.
    pub config: ClaudeConfig,
    /// Recommended configuration changes.
    pub recommendations: Vec<ConfigRecommendation>,
}

/// Response of `POST /claude-config/apply`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ApplyConfigResponse {
    /// Always `true` — the recommendation was applied.
    pub applied: bool,
    /// The id of the applied recommendation.
    pub recommendation_id: String,
    /// Checkpoint id created before applying, for undo.
    pub checkpoint_id: String,
}

/// Response of `GET /claude-config/checkpoints`.
#[derive(Debug, Serialize, Deserialize)]
pub struct CheckpointsResponse {
    /// Config checkpoints, newest first.
    pub checkpoints: Vec<crate::core::claude_config::ConfigCheckpoint>,
}

/// Response of `POST /claude-config/checkpoints`.
#[derive(Debug, Serialize, Deserialize)]
pub struct CreateCheckpointResponse {
    /// The new checkpoint's id.
    pub id: String,
}

/// Response of `POST /claude-config/restore`.
#[derive(Debug, Serialize, Deserialize)]
pub struct RestoreResponse {
    /// Always `true` — the config was restored.
    pub restored: bool,
    /// The id of the restored checkpoint.
    pub checkpoint_id: String,
}

/// Response of `DELETE /claude-config/checkpoints/{id}`.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeleteCheckpointResponse {
    /// The id of the deleted checkpoint.
    pub deleted: String,
}

/// Response of `GET /claude-config/profiles`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProfilesResponse {
    /// The built-in deployment profiles.
    pub profiles: Vec<DeploymentProfile>,
}

/// Response of `POST /claude-config/deploy`.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeployProfileResponse {
    /// The name of the deployed profile.
    pub deployed: String,
    /// Checkpoint id created before deploying, for undo.
    pub checkpoint_id: String,
}

/// Response of `POST /claude-config/restart`.
#[derive(Debug, Serialize, Deserialize)]
pub struct RestartResponse {
    /// The tmux session Claude Code was restarted in.
    pub restarted: String,
}

/// Request body for `POST /llm/chat`.
///
/// Why: the Telegram bot and TUI hold conversation history client-side and send
/// it with each turn so the daemon stays stateless about chat sessions.
/// What: the new user `message` plus the prior conversation `history`.
/// Test: `llm_chat_without_overseer_is_503` covers the no-overseer path.
#[derive(Debug, Serialize, Deserialize, utoipa::ToSchema)]
pub struct LlmChatRequest {
    /// The user's message text.
    pub message: String,
    /// Prior conversation history (oldest first); empty starts a new chat.
    #[serde(default)]
    #[schema(value_type = Vec<Object>)]
    pub history: Vec<crate::daemon::llm_overseer::ChatMessage>,
}

/// Response of `POST /llm/chat`.
///
/// Why: the caller needs both the assistant's reply and the updated history
/// (with the user message and reply appended, capped to the rolling window) so
/// it can store the history for the next turn.
/// What: the assistant `reply` text and the updated `history`.
/// Test: `llm_chat_without_overseer_is_503`.
#[derive(Debug, Serialize, Deserialize)]
pub struct LlmChatResponse {
    /// The assistant's reply text.
    pub reply: String,
    /// The updated conversation history, ready for the next turn.
    pub history: Vec<crate::daemon::llm_overseer::ChatMessage>,
}

/// Response of `POST /pair/confirm`.
#[derive(Debug, Serialize, Deserialize)]
pub struct PairConfirmResponse {
    /// Whether the code was valid and the chat is now paired.
    pub success: bool,
    /// The registered chat id, when `success` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    /// Failure reason, when `success` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ── Bug-reporting types (Phase 2 surface + Phase 3 filing) ───────────────────

/// Response of `GET /api/v1/errors`.
///
/// Why: the HTTP fallback for `list_recent_errors` lets sub-agents without
///      MCP connections read captured errors via plain HTTP.
/// What: a JSON array of error summaries with dedup fingerprints.
#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorsResponse {
    /// Deduplicated error summaries, most-recent first.
    pub errors: Vec<ErrorSummary>,
    /// Total count in the response (after limit).
    pub total: usize,
    /// The limit applied to the query.
    pub limit: usize,
}

/// One entry in an [`ErrorsResponse`].
#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorSummary {
    /// SHA-256 hex fingerprint (64 chars) for dedup.
    pub fingerprint: String,
    /// Crate target (tracing event target).
    pub crate_target: String,
    /// Version of the daemon that captured the error.
    pub crate_version: String,
    /// One-line human-readable summary.
    pub summary: String,
    /// Occurrence count across all daemon stores.
    pub occurrences: usize,
    /// Unix timestamp (secs) of the most-recent occurrence.
    pub timestamp_secs: u64,
}

/// Scrubbed-change entry embedded in bug-report HTTP responses.
///
/// Why: HTTP clients need the same scrub-summary the MCP preview tool returns
///      so they can surface the "what was redacted" summary before consenting.
/// What: carries the pattern name and human-readable hint from the scrubber.
/// Test: embedded in `ReportBugHttpResponse` and verified in
///       `report_bug_no_confirm_includes_preview`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ScrubChangeSummary {
    /// Pattern name (e.g. `"env-secret"`, `"path"`, `"jwt"`).
    pub pattern: String,
    /// Human-readable hint describing what was redacted.
    pub hint: String,
}

/// Scrubbed issue preview embedded in HTTP `confirm:false` responses.
///
/// Why: Fix 2 (#P1) — the HTTP `POST /api/v1/report-bug` `confirm:false` path
///      was returning only a "gate note" and discarding the preview. Including
///      the full preview lets HTTP clients inspect the exact title/body/labels
///      and scrub summary before consenting.
/// What: the preview title, Markdown body, labels, and list of scrub changes
///       — identical shape to the MCP `preview_bug_report` response.
/// Test: `report_bug_no_confirm_includes_preview` in `api_tests.rs`.
#[derive(Debug, Serialize, Deserialize)]
pub struct BugReportPreview {
    /// Issue title (already scrubbed).
    pub title: String,
    /// Issue body in GitHub Markdown (already scrubbed).
    pub body: String,
    /// Labels that will be applied to the issue.
    pub labels: Vec<String>,
    /// List of redactions performed by the scrubber.
    pub scrub_changes: Vec<ScrubChangeSummary>,
}

/// Response of `POST /api/v1/report-bug`.
///
/// Why: mirrors the MCP `report_bug` result so HTTP-based sub-agents get the
///      same structure as MCP callers. Fixes 1–3 add `preview` (always present
///      on `confirm:false`) and `rate_limited` (set when the rate-limit guard
///      blocked the filing).
/// What: `filed` is `true` on a successful filing. `note` carries an
///       actionable string when `filed` is `false`. `preview` carries the
///       scrubbed preview on the `confirm:false` path. `rate_limited` is `true`
///       when the per-fingerprint or hourly cap blocked the call.
/// Test: `report_bug_no_confirm_includes_preview`,
///       `report_bug_rate_limited_returns_not_filed` in `api_tests.rs`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ReportBugHttpResponse {
    /// `true` when a GitHub issue was created or incremented.
    pub filed: bool,
    /// `true` when an existing open issue was incremented instead of creating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deduped: Option<bool>,
    /// HTML URL of the issue that was created or incremented.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_url: Option<String>,
    /// Issue number in `bobmatnyc/trusty-tools`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_number: Option<u64>,
    /// Actionable message when `filed` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Scrubbed preview returned on `confirm:false` calls so callers can
    /// inspect title/body/labels/scrub-summary before consenting. Absent on
    /// `confirm:true` responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<BugReportPreview>,
    /// `true` when the rate-limit guard (per-fingerprint 24h window or hourly
    /// cap) blocked the filing. Only set to `true` when the guard fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limited: Option<bool>,
}
