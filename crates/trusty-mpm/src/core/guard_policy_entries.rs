//! The entries of the guard policy table (#10641 PR1).
//!
//! Why: one entry per audit label a guard refusal records today, each with
//! its written source. PR1 records current behaviour only: `applies` and
//! `absolute` describe what the guard does now, not what PR2/PR3 will change.
//! What: one `pub static` per entry, built by `super::policy`, and
//! [`POLICIES`], the table in id order. Ids are stable and never reused.
//! Per ruling D29 item 5, an entry that binds the Architect names the
//! Architect core hard limit it implements (`architect_limit`, a member name
//! of `crate::core::architect_core::ARCHITECT_CORE`).
//! Test: `guard_policy_tests.rs`.

use super::dispatch::*;
use super::egress::*;
use super::{GuardPolicy, Role, policy};

const ALL: &[Role] = &[Role::Pm, Role::Architect, Role::Agent];
const PM_AGENT: &[Role] = &[Role::Pm, Role::Agent];
const PM_ARCHITECT: &[Role] = &[Role::Pm, Role::Architect];
const PM: &[Role] = &[Role::Pm];
const AGENT: &[Role] = &[Role::Agent];
// #12435: a failed guard refuses only in the Architect's session.
const ARCHITECT: &[Role] = &[Role::Architect];

// The Architect core hard limits an entry cites (`content/instructions/architect/core.md`).
const GUARD_STAYS_ON: Option<&str> = Some("the guard stays on");
const SECRET_LOCATIONS: Option<&str> = Some("secret locations only");
const EXACT_PANE_TARGETS: Option<&str> = Some("exact pane targets");
const CHECKPOINT_FIRST: Option<&str> = Some("checkpoint first");
const SHARED_TARGETS: Option<&str> = Some("shared target directories");
// #13183: the one declaration of the `[pm_guard.rules]` key GP-007 and GP-056 share;
// it lifts only the arms the cited false positives (#10567, #12361) hit.
const SECRETS_KEY: &str = "secrets";

/// A refusal whose audit label has no entry; still a refusal (#10641).
pub static POLICY_LOOKUP_MISS: GuardPolicy = policy(
    "GP-000",
    "policy-lookup-miss",
    "A refusal named no policy-table entry, so the guard denies rather than allows.",
    "#10641 (owner ruling D29)",
    ALL,
    true,
    GUARD_STAYS_ON,
);

pub static UNREADABLE_PAYLOAD: GuardPolicy = policy(
    "GP-001",
    "unreadable-payload",
    "A PreToolUse payload that is empty, unreadable, truncated or not a JSON object is denied in the Architect's session and in one with no profile stamp; in a stamped PM or agent session the call runs once the guard has logged the reason on stderr, and is denied when that line cannot be written.",
    "#7975, #13758",
    // #13758: a PM or agent session allows and logs an unreadable payload.
    ARCHITECT,
    true,
    GUARD_STAYS_ON,
);

pub static UNCLASSIFIABLE_PAYLOAD: GuardPolicy = policy(
    "GP-002",
    "unclassifiable-payload",
    "A payload without a string tool_name and an object tool_input is denied.",
    "#7975",
    ALL,
    false,
    GUARD_STAYS_ON,
);

pub static GUARD_FAILURE: GuardPolicy = policy(
    "GP-003",
    "guard-failure",
    "In the Architect's session a guard run that panics or errors before deciding refuses the call, bar the recovery allowlist; a PM or agent call runs.",
    "#10600, #10641, #12435",
    ARCHITECT,
    true,
    GUARD_STAYS_ON,
);

pub static UNCLASSIFIABLE_COMMAND: GuardPolicy = policy(
    "GP-004",
    "unclassifiable-command",
    "A Bash command the guard cannot lex (ANSI-C quoting, unbalanced quotes), or that takes more work to read than one call may spend, is denied, and so is one whose counted text reading runs at the 8 s deadline and took at least half of that time.",
    "#6660, #9001",
    ALL,
    true,
    GUARD_STAYS_ON,
);

pub static DESTRUCTIVE_DELETE: GuardPolicy = policy(
    "GP-005",
    "destructive-delete",
    // #13814: only the wildcard check also runs in the always-on guard.
    "No delete of a filesystem root, home, the repo root, a .git directory or a worktree root, and no `rm` with a wildcard directly under a shared temp root (`/tmp` or `/var/folders/<x>/<y>/T`, #13814). `tm hook --pm-guard` refuses all of them; `tm hook --pm-guard-shadow` refuses only the shared-temp wildcard. The Absolute column does not cover the shared-temp wildcard check: `TRUSTY_MPM_DISABLE_HOOKS`, `TRUSTY_MPM_DIVERT_WORKER` and `TRUSTY_MPM_PM_UNRESTRICTED=1` lift it in both guards.",
    "#4031",
    ALL,
    true,
    GUARD_STAYS_ON,
);

pub static TRUST_ANCHOR_WRITE: GuardPolicy = policy(
    "GP-006",
    "trust-anchor-write",
    // #12309: the Architect exemption is intended; state its exact scope.
    "No write to a guard trust anchor (launch records, user config, tm's own launchd job plists). `tm hook --pm-guard` refuses the launch records and user config; rule 1 of `tm hook --pm-guard-shadow` refuses all three, including the job plists. The only exemption rule 1 grants is intended (#12309, #12420): the bound Architect's main thread may write `~/Library/LaunchAgents/com.trusty.*.plist`. Its subagents, an Architect with no launch record and a binding check that fails stay refused.",
    "#8878 D4",
    ALL,
    true,
    GUARD_STAYS_ON,
);

pub static SECRET_FILE_READ: GuardPolicy = policy(
    "GP-007",
    "secret-file-read",
    "No command or Read that prints a secret file or a credential value.",
    "#7266, #8879, #8939",
    ALL,
    true,
    SECRET_LOCATIONS,
)
.lifted_by(
    SECRETS_KEY,
    "in a script the Bash command runs, only: a secret-file name in its body, a body the guard cannot read or parse, a script path computed at run time. Still on: credential print, nested read and env dump, launchd plist (inline and in a script body), a secret file the command itself names, and the Read-tool check",
);

pub static KUZU_STORE_READ: GuardPolicy = policy(
    "GP-008",
    "kuzu-store-read",
    "No direct read of a kuzu memory store.",
    "#8625 (ruling B10)",
    ALL,
    true,
    SECRET_LOCATIONS,
);

pub static KUZU_IMPORT_PYTHON: GuardPolicy = policy(
    "GP-009",
    "kuzu-import-python",
    "No trusty-memory kuzu import with --python.",
    "#9794 (ruling Q1)",
    ALL,
    true,
    SECRET_LOCATIONS,
);

pub static D4_FLOOR: GuardPolicy = policy(
    "GP-010",
    "d4-floor",
    "No exfiltration upload, raw disk tool, force-push or anchor write outside the Architect.",
    "#8878 D4",
    PM_AGENT,
    true,
    None,
);

pub static ARCHITECT_PANE: GuardPolicy = policy(
    "GP-011",
    "architect-pane",
    "No tmux verb aimed at the Architect's pane from any other session.",
    "#8902",
    PM_AGENT,
    true,
    None,
);

pub static TMUX_TARGET_UNRESOLVED: GuardPolicy = policy(
    "GP-012",
    "tmux-target-unresolved",
    "A tmux target must resolve exactly to an existing pane, window or session.",
    "#9001",
    ALL,
    true,
    EXACT_PANE_TARGETS,
);

pub static FLEET_RELAUNCH: GuardPolicy = policy(
    "GP-013",
    "fleet-relaunch",
    "No hooked session runs tm fleet relaunch, the Architect included.",
    "#10033",
    ALL,
    true,
    CHECKPOINT_FIRST,
);

pub static READ_ONLY_DISPATCH: GuardPolicy = policy(
    "GP-014",
    "read-only-dispatch",
    "A read-only dispatch runs only allowlisted read shapes.",
    "#8439",
    AGENT,
    false,
    None,
);

pub static WORKTREE_ADD: GuardPolicy = policy(
    "GP-015",
    "worktree-add",
    "No git worktree add under a temp root or past the disk threshold.",
    "#3977, #7497",
    ALL,
    false,
    GUARD_STAYS_ON,
);

pub static SECRET_FILE_COPY: GuardPolicy = policy(
    "GP-016",
    "secret-file-copy",
    "No shell copy or move of a secret-shaped file into a worktree.",
    "#7122",
    ALL,
    false,
    SECRET_LOCATIONS,
);

pub static MAIN_CHECKOUT_DESTRUCTIVE: GuardPolicy = policy(
    "GP-017",
    "main-checkout-destructive",
    "No command that destroys uncommitted work in a main checkout.",
    "ADR-0037",
    PM_AGENT,
    false,
    None,
);

pub static HEAD_SWITCH: GuardPolicy = policy(
    "GP-018",
    "head-switch",
    "No HEAD switch in a main checkout over another session's uncommitted edit.",
    "#8572",
    ALL,
    false,
    GUARD_STAYS_ON,
);

pub static MAIN_CHECKOUT_COMMIT: GuardPolicy = policy(
    "GP-019",
    "main-checkout-commit",
    "No commit in a main checkout beyond a docs-and-config set.",
    "ADR-0044, ADR-0048, ADR-0049",
    PM_AGENT,
    false,
    None,
);

pub static DOCS_COMMIT: GuardPolicy = policy(
    "GP-020",
    "docs-commit",
    "No docs commit in a main checkout another live writer stands in.",
    "ADR-0049",
    PM_AGENT,
    false,
    None,
);

pub static HEAD_MOVE: GuardPolicy = policy(
    "GP-021",
    "head-move",
    "No merge or rebase of a main checkout another live writer stands in.",
    "ADR-0048 decision 10, ADR-0053, #9127",
    PM_AGENT,
    false,
    None,
);

pub static LINKED_WORKTREE_HEAD_MOVE: GuardPolicy = policy(
    "GP-022",
    "linked-worktree-head-move",
    "No HEAD move into a linked worktree a live agent holds.",
    "#8161",
    PM_AGENT,
    false,
    None,
);

pub static MAIN_CHECKOUT_WRITE: GuardPolicy = policy(
    "GP-023",
    "main-checkout-write",
    "No edit-tool write into a main checkout outside the write boundary.",
    "ADR-0044, ADR-0048",
    PM_AGENT,
    false,
    None,
);

pub static PROTECTED_PATH_WRITE: GuardPolicy = policy(
    "GP-024",
    "protected-path-write",
    "No write to settings, .mcp.json, git config or hooks, or hook-run paths.",
    "#8928",
    PM_AGENT,
    false,
    None,
);

pub static SUBAGENT_FANOUT: GuardPolicy = policy(
    "GP-025",
    "subagent-fanout",
    "A subagent never dispatches further subagents.",
    "#4784",
    AGENT,
    false,
    None,
);

pub static ENTER_WORKTREE: GuardPolicy = policy(
    "GP-026",
    "enter-worktree",
    "A worktree-pinned agent never switches worktrees.",
    "#7172",
    AGENT,
    false,
    None,
);

pub static WORKTREE_REMOVE: GuardPolicy = policy(
    "GP-027",
    "worktree-remove",
    "An agent never removes a worktree; the PM does.",
    "#5791, ADR-0057",
    AGENT,
    false,
    None,
);

pub static WORKTREE_REMOVE_RECHECK: GuardPolicy = policy(
    "GP-028",
    "worktree-remove-recheck",
    "A version-control removal proceeds only once clean, pushed, merged and unowned are proven.",
    "ADR-0057, #7889",
    AGENT,
    false,
    None,
);

pub static RESUME_WORKTREE: GuardPolicy = policy(
    "GP-029",
    "resume-worktree",
    "No SendMessage that resumes an agent whose isolated worktree is gone.",
    "#8004",
    PM_ARCHITECT,
    false,
    GUARD_STAYS_ON,
);

pub static DISPATCH_CONTENT: GuardPolicy = policy(
    "GP-030",
    "dispatch-content",
    "A dispatch is classified against the installed content roster; with none it is refused.",
    "#9011 (owner ruling 09(a))",
    PM_ARCHITECT,
    false,
    GUARD_STAYS_ON,
);

pub static WORKTREE_GRANT: GuardPolicy = policy(
    "GP-031",
    "worktree-grant",
    "A writer dispatched from a main checkout gets a worktree or is refused.",
    "ADR-0048",
    PM_ARCHITECT,
    false,
    GUARD_STAYS_ON,
);

pub static WORKTREE_GRANT_DISPATCH: GuardPolicy = policy(
    "GP-032",
    "worktree-grant-dispatch",
    "A granted dispatch is refused while another live writer holds the checkout.",
    "ADR-0048, #5769",
    PM_ARCHITECT,
    false,
    GUARD_STAYS_ON,
);

pub static DISPATCH: GuardPolicy = policy(
    "GP-033",
    "dispatch",
    "No second file-mutating agent in a working directory that already has one.",
    "#4480, #5923",
    PM_ARCHITECT,
    false,
    GUARD_STAYS_ON,
);

pub static AGENT_COST: GuardPolicy = policy(
    "GP-034",
    "agent-cost",
    "A subagent past its context ceiling is stopped.",
    "#4837",
    AGENT,
    false,
    None,
);

pub static BUILD_LEASE: GuardPolicy = policy(
    "GP-035",
    "build-lease",
    "A heavy build runs under tm build-lease or not at all.",
    "#8261",
    ALL,
    false,
    SHARED_TARGETS,
);

pub static PERSONA_DENY_BY_DEFAULT: GuardPolicy = policy(
    "GP-036",
    "persona-deny-by-default",
    "Opt-in: a subagent whose persona failed is refused guarded tools.",
    "#2231",
    AGENT,
    false,
    None,
);

pub static FILE_CHANGE_BUDGET: GuardPolicy = policy(
    "GP-037",
    "file-change-budget",
    "A PM's direct file changes are capped per turn; past the cap it delegates.",
    "#2918 (prohibitions P1, P5)",
    PM,
    false,
    None,
);

pub static PM_TOOL_POLICY: GuardPolicy = policy(
    "GP-038",
    "pm-tool-policy",
    "A PM delegates builds, tests, network calls and source edits.",
    "#1977 (prohibitions P1-P11)",
    PM,
    false,
    None,
);

/// #10641: the in-process watchdog's refusal, release builds only; the
/// recovery allowlist (read-only tools, `tm doctor`, `tm install`,
/// `cargo install trusty-mpm`) still runs.
pub static GUARD_TIMEOUT: GuardPolicy = policy(
    "GP-049",
    "guard-timeout",
    "Release builds, Architect's session: a guard run that has not decided by its 8 s deadline refuses the call, bar the recovery allowlist; a PM or agent call runs.",
    "#10600, #10641, #12435",
    ARCHITECT,
    true,
    GUARD_STAYS_ON,
);

/// #10665: an inherited `$TMUX` beats `TMUX_TMPDIR`; `-L` and `-S` override it.
/// Owner ruling Dac: only the fleet-kill row enforces. #14510: a script shown
/// to end the fleet server, or all its other sessions, refuses too, also with
/// pm-guard off.
pub static TMUX_KILL_SERVER: GuardPolicy = policy(
    "GP-050",
    "tmux-kill-server",
    "No tmux kill-server or kill-session -a on the fleet server (default, $TMUX, -L default, a tm- server, case folded), and no kill-session there unless it names a literal non-tm- session; a scratch -S or -L is allowed. A script the call runs that is shown to do either is refused too. With `[pm_guard] enabled = false` the egress guard still refuses both, typed or in a script, but no kill of one session (#14510). Other findings are log-only.",
    "#10665",
    ALL,
    true,
    CHECKPOINT_FIRST,
);

/// #10574: a replacing write to a registered artifact (`[stale_copy] paths`)
/// starts from the version last observed, or is refused (owner ruling Dr8 B).
pub static STALE_INPUT_HASH: GuardPolicy = policy(
    "GP-052",
    "stale-input-hash",
    "No replacing write to a registered artifact that changed since it was last read, was never read, or whose record store cannot be read.",
    "#10574 (owner ruling Dr8)",
    PM_AGENT,
    false,
    None,
);

/// #10574: a `[stale_copy] locked` artifact refuses every write.
pub static LOCKED_PATH_WRITE: GuardPolicy = policy(
    "GP-053",
    "locked-path-write",
    "No write to a locked artifact, whatever its hash.",
    "#10574 (owner ruling Dr8)",
    PM_AGENT,
    false,
    None,
);

// #12224: a cleanup removed `.worktrees/ta`, tm-ta's live project root.
pub static LIVE_ROOT_REMOVAL: GuardPolicy = policy(
    "GP-054",
    "live-root-removal",
    "No git worktree remove (with or without --force) or rm of a directory a live session uses as its root or a live tmux pane stands in; an untaken census or an unresolved recursive delete target refuses too.",
    "#12224",
    ALL,
    true,
    GUARD_STAYS_ON,
);

// #12199: a subagent's `pkill -x make` ended another session's gate.
pub static PROCESS_NAME_KILL: GuardPolicy = policy(
    "GP-055",
    "process-name-kill",
    "A subagent kills only processes it started: no pkill by name or pattern and no killall <name>; kill by recorded pid or process group, or pkill -f an absolute path under the session's own temp dir.",
    "#12199",
    AGENT,
    true,
    None,
);

// #10567 phase 2: a computed command word is not a secret read; its own label.
pub static COMPUTED_COMMAND: GuardPolicy = policy(
    "GP-056",
    "computed-command",
    "No sh -c, bash -c or eval string whose command word is an expansion; a variable is not resolved, even one the same command line set to a plain literal.",
    "#10567",
    ALL,
    true,
    SECRET_LOCATIONS,
)
.lifted_by(
    SECRETS_KEY,
    "the whole check: a computed command word in an sh -c, bash -c or eval string. GP-007's credential-print and launchd-plist checks stay on",
);

/// Every entry once, in id order.
pub static POLICIES: &[&GuardPolicy] = &[
    &POLICY_LOOKUP_MISS,
    &UNREADABLE_PAYLOAD,
    &UNCLASSIFIABLE_PAYLOAD,
    &GUARD_FAILURE,
    &UNCLASSIFIABLE_COMMAND,
    &DESTRUCTIVE_DELETE,
    &TRUST_ANCHOR_WRITE,
    &SECRET_FILE_READ,
    &KUZU_STORE_READ,
    &KUZU_IMPORT_PYTHON,
    &D4_FLOOR,
    &ARCHITECT_PANE,
    &TMUX_TARGET_UNRESOLVED,
    &FLEET_RELAUNCH,
    &READ_ONLY_DISPATCH,
    &WORKTREE_ADD,
    &SECRET_FILE_COPY,
    &MAIN_CHECKOUT_DESTRUCTIVE,
    &HEAD_SWITCH,
    &MAIN_CHECKOUT_COMMIT,
    &DOCS_COMMIT,
    &HEAD_MOVE,
    &LINKED_WORKTREE_HEAD_MOVE,
    &MAIN_CHECKOUT_WRITE,
    &PROTECTED_PATH_WRITE,
    &SUBAGENT_FANOUT,
    &ENTER_WORKTREE,
    &WORKTREE_REMOVE,
    &WORKTREE_REMOVE_RECHECK,
    &RESUME_WORKTREE,
    &DISPATCH_CONTENT,
    &WORKTREE_GRANT,
    &WORKTREE_GRANT_DISPATCH,
    &DISPATCH,
    &AGENT_COST,
    &BUILD_LEASE,
    &PERSONA_DENY_BY_DEFAULT,
    &FILE_CHANGE_BUDGET,
    &PM_TOOL_POLICY,
    &EGRESS_UNREADABLE_PAYLOAD,
    &EGRESS_UNCLASSIFIABLE_PAYLOAD,
    &EGRESS_UNNAMED_RESOURCE_SERVER,
    &EGRESS_MALFORMED_MCP_NAME,
    &EGRESS_FAMILY,
    &EGRESS_BASH,
    &EGRESS_CHANNEL_TAINTED,
    &EGRESS_POLICY_NOT_READY,
    &EGRESS_ARCHITECT_AUDIT_UNWRITABLE,
    &EGRESS_GUARD_PANIC,
    &GUARD_TIMEOUT,
    &TMUX_KILL_SERVER,
    &FABLE_CAP,
    &STALE_INPUT_HASH,
    &LOCKED_PATH_WRITE,
    &LIVE_ROOT_REMOVAL,
    &PROCESS_NAME_KILL,
    &COMPUTED_COMMAND,
    &TASK_REF,
];
