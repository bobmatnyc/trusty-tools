//! Runtime adapter trait and concrete implementations.
//!
//! Why: the session manager must be able to swap different runtime backends
//! (Claude Code CLI via OAuth, or trusty-code via the direct Anthropic API)
//! without changing its own code. A trait seam here means new adapters slot in
//! without touching the manager.
//! What: defines [`RuntimeAdapter`] trait, [`RuntimeError`] error type, the
//! [`RuntimeKind`] selector + its [`build_adapter`] factory, re-exports the
//! the concrete adapters ([`ClaudeCodeAdapter`], [`TcodeAdapter`]), and
//! re-exports [`build_inplace_resume_command`]/[`InPlaceResumeCommand`] — the
//! `tm` CLI's building block for the bare-`tm` in-pane relaunch path (#2023 C).
//! Test: each adapter carries its own unit tests; both are testable without a
//! real tmux binary via a fake tmux driver. `RuntimeKind` parsing/serde is
//! covered by `runtime_kind_*` tests in this module.
//!
//! [`RuntimeAdapter`]: crate::runtime::RuntimeAdapter
//! [`RuntimeError`]: crate::runtime::RuntimeError
//! [`RuntimeKind`]: crate::runtime::RuntimeKind
//! [`build_adapter`]: crate::runtime::build_adapter
//! [`ClaudeCodeAdapter`]: crate::runtime::ClaudeCodeAdapter
//! [`TcodeAdapter`]: crate::runtime::TcodeAdapter
//! [`build_inplace_resume_command`]: crate::runtime::build_inplace_resume_command
//! [`InPlaceResumeCommand`]: crate::runtime::InPlaceResumeCommand

// #8878: every Architect `claude` a CLI launch starts is bound.
pub mod architect_bind;
// #11270: the launch shim execs an Architect spec only against a grant.
pub mod architect_grant;
mod claude_code;
// #8308: the CLI and fleet launches ride the same spec carrier.
pub mod cli_launch;
// #8233: the managed launch is carried to the pane as PARAMETERS, not as a
// typed shell script. `launch_spec` is the carrier, `managed_launch` composes
// it, `launch_report` is the on-exit hint the shim now prints.
pub mod launch_report;
pub mod launch_spec;
mod managed_launch;
mod pane_handshake;
// #7568: the PM system-prompt file and its named-root compiled-prompt refresh.
mod prompt_file;
// #9025: a managed session's remote name is its tmux session name.
pub mod remote_name;
pub(crate) mod stored;
mod tcode;

#[cfg(test)]
pub(crate) mod test_helpers;

pub(crate) use claude_code::session_id_exists;
// #6777: the ONE project-dir encoder. Re-exported so nothing outside
// `claude_code` re-derives Claude Code's `[^A-Za-z0-9]` → `-` fold by hand.
// #7685 made it unconditional: `core::auto_memory_import` resolves a project's
// auto-memory directory with it in production, not only in tests.
pub(crate) use claude_code::encode_project_dir;
// #4467: re-exported so the `transcript_saving` doctor check can read the scrub
// set out of the REAL managed-spawn environment rather than restating the marker
// constant — a check that compared the constant against itself could not fail.
// #8233: the daemon's launch is no longer a shell string, so the check reads the
// STRUCTURED unset list the spec carries instead of parsing `-u` operands.
pub use claude_code::{
    ClaudeCodeAdapter, InPlaceResumeCommand, build_inplace_resume_command,
    build_inplace_resume_command_under,
};
pub(crate) use managed_launch::managed_env_unset;
pub(crate) use tcode::MICRO_EXIT_PREFIX;
pub use tcode::TcodeAdapter;

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::session_manager::ManagedTmuxDriver;

/// Errors produced by a runtime adapter during spawning.
///
/// Why: callers (HTTP handlers, the session manager) need structured errors
/// to map to the right HTTP status and log message.
/// What: one variant per failure class: spawn command failed, tmux unavailable,
/// or required binary not found on PATH.
/// Test: exercised by `ClaudeCodeAdapter` unit tests.
#[derive(Debug, Error)]
pub enum RuntimeError {
    /// The spawn command could not be executed in the target pane.
    #[error("spawn failed: {0}")]
    Spawn(String),

    /// tmux was unavailable or a tmux operation failed.
    #[error("tmux unavailable: {0}")]
    TmuxUnavailable(String),

    /// A required binary (e.g. `claude`) was not found on PATH.
    #[error("binary not found: {0}")]
    BinaryNotFound(String),
}

/// Trait for launching an agent runtime inside a named tmux session.
///
/// Why: the session manager calls `spawn` without knowing or caring which
/// runtime backend is in use; the trait is the contract that makes that work.
/// What: one `spawn` method that takes the tmux session name, working directory,
/// and task description and starts the runtime inside the pane. `identify`
/// returns a human-readable backend name for logging.
/// Test: `ClaudeCodeAdapter` is the only MVP implementor; a `FakeTmuxDriver`
/// can substitute the tmux layer for unit tests.
pub trait RuntimeAdapter: Send + Sync {
    /// Start the runtime inside the already-created tmux session `tmux_name`.
    ///
    /// Why: the session manager creates the tmux session first, then calls
    /// `spawn` so the adapter can send the start command into the pane.
    /// What: sends the appropriate shell command(s) to start the runtime in the
    /// named tmux pane; returns `RuntimeError` on any failure. `session_id` is
    /// the managed session's UUID (#2023 component B) — it is exported as
    /// `TM_MANAGED_SESSION_ID` into the pane shell so a command run in that pane
    /// AFTER the runtime exits can identify which managed session it belongs to
    /// (needed by the in-place-relaunch path, #2023 component C). `gh_env`
    /// (#3025) is the CALLER-resolved `GH_TOKEN`/`GH_USER` override pair
    /// (empty when the project has no pinned `gh_account`) — resolution
    /// consults the `ProjectRegistry` and mints a token via `gh auth token`,
    /// both of which the caller (the async daemon spawn handler) must run off
    /// the executor via `tokio::task::spawn_blocking`, so this trait method —
    /// itself synchronous — never does that work internally.
    /// Test: `claude_code_adapter_spawn_sends_env_scrub_command`.
    fn spawn(
        &self,
        tmux_name: &str,
        cwd: &Path,
        task: &str,
        session_id: &str,
        gh_env: &[(String, String)],
    ) -> Result<(), RuntimeError>;

    /// Start the runtime in a RESUME context — prefer conversation continuity.
    ///
    /// Why (#1744): when resuming a managed session that exited ungracefully
    /// (tmux pane killed, terminal closed without `/quit`), the operator wants
    /// the prior conversation restored. Passing `--resume <claude_session_id>`
    /// restores the exact Claude Code conversation; an unknown or stale id
    /// starts fresh (#6765 removed the `--continue` fallback, which resolved
    /// against the managed store rather than the intended conversation).
    /// The default implementation delegates to [`Self::spawn`] (no resume flag),
    /// which is correct for the `tcode` adapter and any other runtime that does
    /// not support conversation continuity.
    /// What: same contract as `spawn` but with an optional `claude_session_id` for
    /// the `--resume` flag, an optional `pane_id` (the record's stored
    /// tmux pane identity, sibling-window hijack fix, follow-up to #2456) so
    /// the resume command lands in the SPECIFIC pane the session is bound to
    /// rather than whichever pane tmux considers active, plus the same
    /// `session_id` (managed session UUID, #2023 component B) forwarded to
    /// [`Self::spawn`] for the `TM_MANAGED_SESSION_ID` pane-shell export.
    /// Called by `resume_managed` instead of `spawn`.
    /// Test: `spawn_resume_with_id_uses_resume_flag`,
    /// `spawn_resume_targets_stored_pane_id_when_known`,
    /// `spawn_resume_falls_back_to_session_target_when_pane_id_unknown` in
    /// `claude_code` tests.
    #[allow(clippy::too_many_arguments)]
    fn spawn_resume(
        &self,
        tmux_name: &str,
        pane_id: Option<&str>,
        cwd: &Path,
        task: &str,
        claude_session_id: Option<&str>,
        session_id: &str,
        gh_env: &[(String, String)],
    ) -> Result<(), RuntimeError> {
        let _ = (pane_id, claude_session_id);
        self.spawn(tmux_name, cwd, task, session_id, gh_env)
    }

    /// Return a short human-readable name for this runtime backend.
    ///
    /// Why: logs and status responses need to identify which runtime is in use
    /// so operators can distinguish `claude-code` from `tcode` sessions.
    /// What: returns the [`RuntimeKind::as_str`] spelling, like `"claude-code"`.
    /// Test: `claude_code_adapter_identifies`.
    fn identify(&self) -> &str;
}

/// Selector for which runtime backend a managed session uses.
///
/// Why: the spawn endpoint and `tm session new` let the operator pick a backend
/// (`runtime=tcode` / `--runtime tcode`); the choice must survive on the
/// persisted [`crate::session_manager::SessionRecord`] so `resume` re-spawns the
/// SAME backend rather than silently reverting to the default.
/// What: an enum with `Default` = [`RuntimeKind::ClaudeCode`] (so
/// existing behavior is unchanged), stable serde wire strings (`"claude-code"`,
/// `"tcode"`, `"tcode-micro"`), `FromStr` for HTTP parsing, and a `clap::ValueEnum` impl so the
/// `--runtime` CLI flag rejects bad values at parse time rather than at the HTTP
/// layer (#1213). The `ValueEnum` value names are pinned to the same kebab-case
/// spellings as the serde wire form so the CLI and HTTP surfaces never diverge.
/// Test: `runtime_kind_default_is_claude_code`, `runtime_kind_from_str_*`,
/// `runtime_kind_serde_round_trip`, `runtime_kind_value_enum_matches_wire`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeKind {
    /// Claude Code CLI over OAuth (the default; `ANTHROPIC_API_KEY` is scrubbed).
    #[value(name = "claude-code")]
    ClaudeCode,
    /// trusty-code (`tcode`) over the direct Anthropic API (`ANTHROPIC_API_KEY`).
    #[value(name = "tcode")]
    Tcode,
    /// `tcode` in micro mode (`--mode micro`), opt-in (#13775).
    #[value(name = "tcode-micro")]
    TcodeMicro,
}

impl Default for RuntimeKind {
    /// Why: existing callers that omit a runtime selector must keep getting the
    /// Claude Code path so behavior is unchanged (#1203 acceptance criterion).
    /// What: returns [`RuntimeKind::ClaudeCode`].
    /// Test: `runtime_kind_default_is_claude_code`.
    fn default() -> Self {
        RuntimeKind::ClaudeCode
    }
}

impl RuntimeKind {
    /// Return the stable wire/log string for this kind.
    ///
    /// Why: logs, the persisted record, and the HTTP/CLI surface all need one
    /// canonical spelling per backend so they never drift.
    /// What: `"claude-code"`, `"tcode"` or `"tcode-micro"` (matches the adapters' `identify()`).
    /// Test: `runtime_kind_as_str_matches_identify`.
    pub fn as_str(&self) -> &'static str {
        match self {
            RuntimeKind::ClaudeCode => "claude-code",
            RuntimeKind::Tcode => "tcode",
            RuntimeKind::TcodeMicro => "tcode-micro",
        }
    }
}

impl FromStr for RuntimeKind {
    type Err = RuntimeError;

    /// Parse a runtime selector from an HTTP field or CLI flag value.
    ///
    /// Why: `runtime=tcode` (HTTP) and `--runtime tcode` (CLI) arrive as free
    /// strings that must map to a known backend or be rejected with a clear
    /// error rather than silently defaulting.
    /// What: accepts `claude-code`/`claude`/`claude_code` → `ClaudeCode` and
    /// `tcode`/`trusty-code` → `Tcode`, `tcode-micro` → `TcodeMicro` (case-insensitive); any other value is a
    /// `RuntimeError::Spawn` describing the supported values.
    /// Test: `runtime_kind_from_str_accepts_known`, `runtime_kind_from_str_rejects_unknown`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude-code" | "claude_code" | "claude" => Ok(RuntimeKind::ClaudeCode),
            "tcode" | "trusty-code" => Ok(RuntimeKind::Tcode),
            "tcode-micro" => Ok(RuntimeKind::TcodeMicro),
            other => Err(RuntimeError::Spawn(format!(
                "unknown runtime '{other}'; supported values: claude-code, tcode, tcode-micro"
            ))),
        }
    }
}

/// Build the concrete [`RuntimeAdapter`] for a [`RuntimeKind`].
///
/// Why: the spawn and resume HTTP handlers must turn the persisted/selected
/// runtime kind into an adapter without hard-coding `ClaudeCodeAdapter`; one
/// factory keeps that mapping in a single place so adding a backend touches only
/// this function and the enum.
/// What: returns a boxed adapter wrapping the shared tmux driver — a
/// [`ClaudeCodeAdapter`] or [`TcodeAdapter`]. #8436: it takes no trusty-memory
/// verdict — a Claude Code launch turns auto memory off unconditionally.
/// Test: `build_adapter_returns_matching_identify`.
///
/// #8233: `framework_root` is the `…/.trusty-mpm` directory the launch reads and
/// writes — `DaemonState::framework_root()` on every daemon route,
/// `FrameworkPaths::default().root` in the `tm` CLI. It is an ARGUMENT because
/// `ClaudeCodeAdapter` used to resolve it (and the `~/.trusty-tools` state home
/// beside it) from the process home on each spawn, which made a test driving the
/// real route redeploy the bundled catalog into the operator's live framework
/// directory. `TcodeAdapter` writes neither and ignores it.
pub fn build_adapter(
    kind: RuntimeKind,
    tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>,
    framework_root: &std::path::Path,
) -> Box<dyn RuntimeAdapter> {
    match kind {
        RuntimeKind::ClaudeCode => Box::new(ClaudeCodeAdapter::new(tmux, framework_root)),
        RuntimeKind::Tcode => Box::new(TcodeAdapter::new(tmux)),
        RuntimeKind::TcodeMicro => Box::new(TcodeAdapter::new_micro(tmux)),
    }
}

/// [`build_adapter`] for a launch the `tm` CLI starts in its own process
/// (`tm meta run`, #12077): Claude Code carries this process's sandbox opt-in
/// ([`crate::core::claude_sandbox::sandbox_opted_in`]).
///
/// Why: that path has no spawn request or record to carry the switch, and in
/// 1.14.15 its spawn was sandboxed.
/// Test: `a_cli_adapter_honours_the_process_switch_12077`.
pub fn build_cli_adapter(
    kind: RuntimeKind,
    tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>,
    framework_root: &std::path::Path,
) -> Box<dyn RuntimeAdapter> {
    match kind {
        RuntimeKind::ClaudeCode => Box::new(
            ClaudeCodeAdapter::new(tmux, framework_root)
                .with_claude_sandbox(crate::core::claude_sandbox::sandbox_opted_in()),
        ),
        kind => build_adapter(kind, tmux, framework_root),
    }
}

/// [`build_adapter`] for a persisted `record`: its runtime, and for Claude
/// Code its sandbox opt-in (#12077).
///
/// Why: a resume or relaunch of a session must honour the sandbox choice made
/// when it was spawned, and the record is the one place that choice survives.
/// What: a [`ClaudeCodeAdapter`] carrying `record.claude_sandbox`; any other
/// runtime is [`build_adapter`] unchanged.
/// Test: `a_record_adapter_carries_the_sandbox_opt_in_12077`.
pub fn build_record_adapter(
    record: &crate::session_manager::SessionRecord,
    tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>,
    framework_root: &std::path::Path,
) -> Box<dyn RuntimeAdapter> {
    match record.runtime {
        RuntimeKind::ClaudeCode => Box::new(
            ClaudeCodeAdapter::new(tmux, framework_root).with_claude_sandbox(record.claude_sandbox),
        ),
        kind => build_adapter(kind, tmux, framework_root),
    }
}

/// [`build_record_adapter`] for a daemon launch from an async route (#13775).
///
/// Why: a `tcode-micro` launch first probes `tcode run-task --help`, which can
/// take up to ten seconds, and `RuntimeAdapter::spawn` is sync.
/// What: for `tcode-micro`, [`TcodeAdapter::new_micro_probed`], whose probe
/// runs on tokio's blocking pool; every other runtime is
/// [`build_record_adapter`] unchanged. #14843: a Claude Code `worker`
/// session's adapter carries [`ClaudeCodeAdapter::with_worker_sandbox`];
/// a `tcode` worker gets no Claude Code sandbox (named gap).
/// Test: `the_micro_probe_runs_off_the_async_worker`,
/// `a_micro_request_starts_a_new_session_beside_any_live_session`,
/// `a_worker_launch_is_sandboxed_without_the_opt_in_14843`.
pub async fn build_launch_adapter(
    record: &crate::session_manager::SessionRecord,
    tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>,
    framework_root: &std::path::Path,
    worker: bool,
) -> Box<dyn RuntimeAdapter> {
    match record.runtime {
        RuntimeKind::TcodeMicro => Box::new(TcodeAdapter::new_micro_probed(tmux).await),
        // See #14843: the daemon's in-memory worker kind, never the record.
        RuntimeKind::ClaudeCode => Box::new(
            ClaudeCodeAdapter::new(tmux, framework_root)
                .with_claude_sandbox(record.claude_sandbox)
                .with_worker_sandbox(worker),
        ),
        _ => build_record_adapter(record, tmux, framework_root),
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::FakeTmux;
    use super::*;

    #[test]
    fn runtime_kind_default_is_claude_code() {
        assert_eq!(RuntimeKind::default(), RuntimeKind::ClaudeCode);
    }

    #[test]
    fn runtime_kind_as_str_matches_identify() {
        assert_eq!(RuntimeKind::ClaudeCode.as_str(), "claude-code");
        assert_eq!(RuntimeKind::Tcode.as_str(), "tcode");
        assert_eq!(RuntimeKind::TcodeMicro.as_str(), "tcode-micro");
    }

    #[test]
    fn runtime_kind_from_str_accepts_known() {
        assert_eq!(
            "claude-code".parse::<RuntimeKind>().unwrap(),
            RuntimeKind::ClaudeCode
        );
        assert_eq!(
            "CLAUDE".parse::<RuntimeKind>().unwrap(),
            RuntimeKind::ClaudeCode
        );
        assert_eq!("tcode".parse::<RuntimeKind>().unwrap(), RuntimeKind::Tcode);
        assert_eq!(
            "trusty-code".parse::<RuntimeKind>().unwrap(),
            RuntimeKind::Tcode
        );
    }

    #[test]
    fn runtime_kind_from_str_rejects_unknown() {
        let err = "gpt".parse::<RuntimeKind>().unwrap_err();
        assert!(err.to_string().contains("unknown runtime"));
    }

    #[test]
    fn runtime_kind_serde_round_trip() {
        for &kind in RuntimeKind::value_variants() {
            let json = serde_json::to_string(&kind).unwrap();
            let back: RuntimeKind = serde_json::from_str(&json).unwrap();
            assert_eq!(kind, back);
        }
        // The wire form must be the kebab-case spelling.
        assert_eq!(
            serde_json::to_string(&RuntimeKind::ClaudeCode).unwrap(),
            "\"claude-code\""
        );
        assert_eq!(
            serde_json::to_string(&RuntimeKind::Tcode).unwrap(),
            "\"tcode\""
        );
    }

    #[test]
    fn runtime_kind_value_enum_matches_wire() {
        // The clap CLI value names must be byte-identical to the serde wire form
        // and `as_str`, so `--runtime <x>` and `runtime=<x>` accept the same set.
        for &kind in RuntimeKind::value_variants() {
            let value = kind.to_possible_value().expect("kind has a CLI value");
            assert_eq!(value.get_name(), kind.as_str());
            // Round-trips back through the HTTP-side `FromStr` parser.
            let parsed = kind.as_str().parse::<RuntimeKind>().expect("parses");
            assert_eq!(parsed, kind);
        }
        // The CLI exposes exactly the supported backends, in order.
        let names: Vec<String> = RuntimeKind::value_variants()
            .iter()
            .map(|k| k.to_possible_value().unwrap().get_name().to_owned())
            .collect();
        assert_eq!(names, ["claude-code", "tcode", "tcode-micro"]);
    }

    #[test]
    fn build_adapter_returns_matching_identify() {
        let tmux = FakeTmux::new();
        // #8233: a named root; neither adapter touches it while merely
        // identifying itself.
        let root = std::env::temp_dir()
            .join("tm-inert-root")
            .join(".trusty-mpm");
        let claude = build_adapter(RuntimeKind::ClaudeCode, tmux.clone(), &root);
        assert_eq!(claude.identify(), "claude-code");
        let tcode = build_adapter(RuntimeKind::Tcode, tmux.clone(), &root);
        assert_eq!(tcode.identify(), "tcode");
        let micro = build_adapter(RuntimeKind::TcodeMicro, tmux, &root);
        assert_eq!(micro.identify(), "tcode-micro");
    }
}
