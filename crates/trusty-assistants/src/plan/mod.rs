//! Scheduled plans: an instruction an assistant runs on a rule (#12835,
//! epic #12834).
//!
//! Why: an assistant needs work that recurs (a daily brief, a weekly check)
//! without a person asking each time. This module is the plan store, the
//! rules and the `ta plan` verbs, the tick that fires a due plan (#12836)
//! and the missed-run rule after downtime (#12837).
//! What: [`rule`] parses the six rule forms and computes the next run as a
//! UTC instant in an IANA zone; [`store`] keeps `<home>/stores/plans.jsonl`,
//! append-only and folded per plan id, with the lock taken per operation;
//! [`cli`] is `ta plan add|edit|list|pause|resume|delete`. #12836: [`tick`]
//! posts each due slot once, [`run`] is the long-lived runner and [`agent`]
//! its macOS launchd agent; #13293: [`watch`] wakes the runner on a store
//! change. #12837: [`catchup`] decides what a late tick
//! runs. #12800: a plan may carry a check ([`check`]): [`check_tick`] looks
//! for new mail ([`check_mail`]) and starts a turn only when there is some.
//! [`role`] is the host role: `ta plan run` fires only on the prod host.
//! Test: `tests` — the whole module; `tests/plan_cli.rs` drives
//! the built binary.

// #12836: the launchd agent, the runner verbs, the loop and the tick.
pub mod agent;
// #13389: the variables a reinstall keeps.
mod agent_env;
// #12837: the missed-run rule.
pub mod catchup;
// #12800: the optional check of a plan, its mail look and its tick.
pub mod check;
pub(crate) mod check_account;
mod check_cli;
pub mod check_mail;
pub mod check_tick;
pub mod cli;
pub(crate) mod cli_run;
// #13141: load the written agent into launchd, once.
pub mod load;
// #12800: `ta plan edit`, in place.
mod edit;
mod record;
// #14729: only the prod host's `ta plan run` fires plans.
pub mod role;
pub mod rule;
pub mod run;
pub mod store;
pub mod tick;
// #13293: the plan-store watch `ta plan run` waits on.
pub mod watch;

#[cfg(test)]
mod tests;

use thiserror::Error;

pub use rule::{Rule, Schedule, next_run, parse_zone, resolve_zone};
pub use store::{Plan, PlanFold, PlanRecord, PlanState, PlanStore, RunState};

/// Exit status of a refused `ta plan` request (bad rule, zone, flag, or an
/// unknown assistant or plan). The console maps it to a 4xx (#12865).
/// Test: `an_invalid_rule_exits_2_with_a_message`.
pub const EXIT_REFUSED: u8 = 2;

/// Why a plan operation failed.
///
/// Why: the console calls `ta plan` as a subprocess and must tell a refused
/// request (exit 2) from a store failure (exit 1).
/// What: [`Self::is_refusal`] is false only for [`Self::Store`],
/// [`Self::Homes`] and [`Self::Role`], the failures a retry may fix.
/// Test: `an_invalid_rule_exits_2_with_a_message`,
/// `a_schedule_without_a_zone_is_refused`.
#[derive(Debug, Error)]
pub enum PlanError {
    /// The command line was malformed.
    #[error("{0}\n\n{usage}", usage = cli::PLAN_USAGE_SHORT)]
    Usage(String),
    /// The rule is not one this build accepts.
    #[error("invalid rule: {0}")]
    InvalidRule(String),
    /// `--tz` or the profile names no IANA zone.
    #[error("unknown time zone `{0}`; give an IANA name such as America/New_York")]
    InvalidZone(String),
    /// Neither `--tz` nor the user profile names a zone.
    #[error(
        "no time zone: pass --tz <IANA zone> or set `timezone` in the user profile (ta config profile)"
    )]
    NoZone,
    /// The instruction is empty.
    #[error("the instruction is empty")]
    EmptyInstruction,
    /// The assistant id names no instance home; the text names the path.
    #[error("{0}")]
    UnknownAssistant(String),
    /// #13284: a create equals only a paused plan, so no plan was added.
    #[error(
        "no plan added: plan `{0}` is the same and is paused; resume it with `ta plan resume {0}`, or delete it and add again"
    )]
    PausedDuplicate(String),
    /// No live plan has this id.
    #[error("unknown plan `{0}`")]
    UnknownPlan(String),
    /// The store could not be opened, locked, read or written.
    #[error("plan store: {0}")]
    Store(#[from] crate::handoff::HandoffError),
    /// The assistants root could not be found or read.
    #[error("assistant homes: {0}")]
    Homes(String),
    /// The runner's data dir (#12836) or assistants root (#13141) conflicts
    /// with the live ask agents'.
    #[error("{0}")]
    DataDir(String),
    /// #12800: a check cannot be saved as asked (its source, account, labels
    /// or rule), or an edit does not fit the plan.
    #[error("{0}")]
    Check(String),
    /// The host role file could not be found, read or written.
    #[error("{0}")]
    Role(#[from] role::RoleError),
}

impl PlanError {
    /// Whether the request itself was refused (exit [`EXIT_REFUSED`]).
    /// Test: `an_invalid_rule_exits_2_with_a_message`.
    pub fn is_refusal(&self) -> bool {
        !matches!(self, Self::Store(_) | Self::Homes(_) | Self::Role(_))
    }
}
