//! The agent check `trusty-memory-admin` runs before any verb (mm-T0q, refs
//! #14699).
//!
//! Why: offline maintenance and recovery open palace stores directly, with no
//! daemon and no scope gate in between. Owner direction 2026-12-30: agents use
//! memory through the daemon only, so the binary that opens stores must refuse
//! an agent caller, and refuse when it cannot tell.
//! What: [`admin_caller_check`] is the one entry point; [`check_admin_caller`]
//! is the same decision over an injected process table and environment. The
//! checks run in order and the first failure refuses:
//!   1. ancestry: `trusty_secrets::ancestry::has_agent_ancestor` from this
//!      process. `true` refuses, and so does any read error (the fail-closed
//!      precedent is trusty-secrets `server/agents_flag.rs`
//!      `refuse_agent_caller` / `judge_agent_caller`).
//!   2. environment: any Claude Code child marker ([`CLAUDE_CHILD_MARKERS`],
//!      the set trusty-mpm `core/claude_env_scrub.rs` reads out of the Claude
//!      Code bundle) or [`TM_SESSION_MARKER`] refuses, whatever its value.
//!      Absence never allows: it only means this check found nothing.
//!
//! A third check, operator presence (macOS LocalAuthentication per destructive
//! run), is NOT implemented: it refuses over SSH and on Linux, so whether
//! headless recovery may need it is an owner decision. Its seam is
//! `commands::admin_cli::run_admin`, after this check and before dispatch.
//!
//! Known limits (tm-trusty-tools signal report, ar-Tpk 2026-12-30):
//! - a process that detaches from its parent (re-parents to pid 1, or is run
//!   through a tmux server, `launchctl` or `osascript`) leaves the agent's
//!   tree, so the ancestry walk no longer sees Claude Code above it
//!   (trusty-secrets `ancestry.rs` module docs); an agent can also strip the
//!   environment markers with `env -u` / `env -i`;
//! - only Claude Code is recognised as an agent: a tcode or Codex caller with
//!   no Claude Code ancestor and no tm marker passes;
//! - an unsandboxed agent running as the same user can still edit the data
//!   files directly. The data-directory write denial is the sandbox's job.
//!
//! Test: `agent_ancestor_is_refused`, `unreadable_ancestry_is_refused`,
//! `a_table_that_cannot_judge_is_refused`, `each_env_marker_is_refused`,
//! `a_clean_operator_is_allowed`.

use thiserror::Error;
use trusty_secrets::ancestry::{OsProcessTable, ProcessTable, has_agent_ancestor};

/// The markers Claude Code sets on every child process.
///
/// A pinned copy of trusty-mpm's `INHERITED_SESSION_MARKERS`
/// (`crates/trusty-mpm/src/core/claude_env_scrub.rs`), which reads them out of
/// the `claude` bundle's child-env injector. trusty-memory does not depend on
/// trusty-mpm, so the list is copied and a test compares it with the source
/// (mm-T0r).
/// Test: `markers_match_trusty_mpm_scrub_list`, `each_env_marker_is_refused`.
pub const CLAUDE_CHILD_MARKERS: &[&str] = &[
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDECODE",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
    "CLAUDE_CODE_EXECPATH",
];

/// The variable tm exports into every managed session (trusty-mpm
/// `runtime/launch_spec.rs`, `harness_root::MANAGED_SESSION_ID_ENV`).
pub const TM_SESSION_MARKER: &str = "TM_MANAGED_SESSION_ID";

/// Why `trusty-memory-admin` refused to run.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AdminRefusal {
    /// A Claude Code process sits at or above this process.
    #[error(
        "trusty-memory-admin refuses an agent caller: a Claude Code process is in this \
         process's ancestry. Run it from a plain terminal; agents use memory through the \
         daemon (`trusty-memory` and the MCP tools)"
    )]
    AgentAncestor,
    /// The ancestry could not be read, so the caller could not be judged.
    #[error(
        "trusty-memory-admin refuses to run: it could not read this process's ancestry \
         ({0}), so it cannot tell an operator from an agent"
    )]
    AncestryUnreadable(String),
    /// An agent-session environment marker is set.
    #[error(
        "trusty-memory-admin refuses an agent caller: {0} is set, which Claude Code or tm \
         sets in an agent session. Run it from a plain terminal"
    )]
    EnvMarker(&'static str),
}

/// Refuse unless this process is judged an operator, not an agent.
///
/// Why: one function, so the signal can change without touching callers.
/// What: [`check_admin_caller`] over the host process table, this process's
/// pid and its real environment.
/// Test: `a_clean_operator_is_allowed`, `agent_ancestor_is_refused` (the
/// injected form).
pub fn admin_caller_check() -> Result<(), AdminRefusal> {
    check_admin_caller(&OsProcessTable, std::process::id(), |name| {
        std::env::var_os(name).is_some()
    })
}

/// [`admin_caller_check`] over an injected table, pid and environment.
///
/// Why: the Fail-Open Check — every branch that cannot decide refuses; only
/// a readable ancestry with no agent AND no marker present allows.
/// What: the ancestry walk first (agent or error refuses), then each marker in
/// [`CLAUDE_CHILD_MARKERS`] and [`TM_SESSION_MARKER`]; `env_has(name)` answers
/// whether `name` is set at all.
/// Test: `agent_ancestor_is_refused`, `unreadable_ancestry_is_refused`,
/// `a_table_that_cannot_judge_is_refused`, `each_env_marker_is_refused`,
/// `a_clean_operator_is_allowed`.
pub fn check_admin_caller(
    table: &dyn ProcessTable,
    pid: u32,
    env_has: impl Fn(&str) -> bool,
) -> Result<(), AdminRefusal> {
    match has_agent_ancestor(table, pid) {
        Ok(false) => {}
        Ok(true) => return Err(AdminRefusal::AgentAncestor),
        Err(e) => return Err(AdminRefusal::AncestryUnreadable(e.to_string())),
    }
    let markers = CLAUDE_CHILD_MARKERS
        .iter()
        .copied()
        .chain(std::iter::once(TM_SESSION_MARKER));
    for name in markers {
        if env_has(name) {
            return Err(AdminRefusal::EnvMarker(name));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "admin_gate_tests.rs"]
mod tests;
