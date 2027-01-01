//! The secondary-user guard: the port of `secondary_users.py`,
//! `secondary_audit.py`, `secondary-guard.py` and `secondary-guard.sh` (#12286, W2f).
//!
//! Why: only the Architect may talk to non-primary users, and only inside
//! Guard A (a per-user session whitelist) and Guard B (interaction classes;
//! ops never); the PreToolUse hook is the control and must fail closed
//! (SPEC-ARCHITECT-SECONDARY-USERS SU-18..24).
//! What: [`cli::run`] is both scripts' command line (`pre-tool`, `prompt`,
//! `reply-check`, `begin`, `sweep`, `cancel`); the rules live in `decide` and `bash`,
//! the audit trail and burst suspension in `audit`, intake and prompt
//! tagging in `intake` and `prompt`, the reply filter and retention in `reply`,
//! what a request's own run needs in [`run`]. Nothing
//! here sends a message or touches a channel.
//! Test: `secondary_cli_matches_python_goldens` (tests/secondary_parity.rs),
//! `hook_program_denies_ops_agent_and_sendmessage_to_a_secondary_user` (tests/hooks_guard.rs).

mod audit;
mod bash;
mod cancel; // #13886: drops the request that waits
pub mod cli;
mod decide;
pub mod emit; // #13879: begin's line is printed, or its request is taken back
mod fsio;
mod intake;
mod options; // See #12599 PR 2
mod prompt; // #13886: the prompt hook, which blocks what it cannot limit
pub(crate) mod pyerr; // #12599 PR 5: also the hooks' tick line
mod registry;
mod reply;
pub mod run; // #13886: one separate run per request
pub(crate) mod sender; // #13875: the hooks and citations ask who sent a turn
mod session;
// #12294 W3e-2: il-cron and il-archive split their command lines with `shlex.split`.
pub(crate) mod shell;
mod text;
mod time;

pub use decide::{Decision, Role};
pub use pyerr::PyErr;
pub use time::Stamp;
