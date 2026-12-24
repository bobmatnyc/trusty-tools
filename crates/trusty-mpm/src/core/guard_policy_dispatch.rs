//! The PM-dispatch content entries of the guard policy table (#12897).
//!
//! Why: split from `guard_policy_entries.rs` to keep both under the 500-SLOC
//! cap, the way `guard_policy_egress.rs` was; these rules read what a PM's own
//! `Agent`/`Task` dispatch asks for (its model, its task line).
//! What: one `pub static` per entry, built by `super::policy`;
//! `guard_policy_entries.rs` lists them in `POLICIES`.
//! Test: `guard_policy_tests.rs`.

use super::{GuardPolicy, Role, policy};

const PM: &[Role] = &[Role::Pm];
const PM_ARCHITECT: &[Role] = &[Role::Pm, Role::Architect];

// The Architect core hard limit an entry cites (`content/instructions/architect/core.md`).
const GUARD_STAYS_ON: Option<&str> = Some("the guard stays on");

/// #11353 (owner ruling Dq7): the Fable cap, applied where a live subagent's
/// model is decided — the PM's `Agent`/`Task` dispatch.
pub static FABLE_CAP: GuardPolicy = policy(
    "GP-051",
    "fable-cap",
    "Only PM, engineer (incl. any *-engineer) and research agents run on a Fable model; any other dispatch that would is refused.",
    "#11353 (owner ruling Dq7)",
    PM_ARCHITECT,
    false,
    GUARD_STAYS_ON,
);

/// #12897: a PM dispatch names its ledger task.
/// Refuse mode only; warn mode lets the dispatch run with a notice.
pub static TASK_REF: GuardPolicy = policy(
    "GP-057",
    "task-ref",
    "Unless [pm] task_ref_mode = \"warn\" (default \"refuse\"), no PM Agent or Task dispatch whose prompt has no line starting `Task: <id>` with an Intent Ledger id (`Task: zz-T0x@0101`, `Task: zz-T0x`).",
    "#12897",
    PM,
    false,
    None,
);
