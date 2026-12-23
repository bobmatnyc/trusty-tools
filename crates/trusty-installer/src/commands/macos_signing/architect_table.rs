//! The trusty-architect rows of the Developer-ID signing table.
//!
//! Why: the architect set holds one row per `trusty-architect-*` binary and
//! grows with each port; kept here so `macos_signing/mod.rs` stays under the
//! SLOC cap. See #12025.
//! What: [`ARCHITECT_SET`] and [`ARCHITECT_ROWS`], the `(binary, set,
//! identifier)` triples `super::SIGNABLE_BINARIES` appends after its other rows.
//! Test: `tests::every_set_member_has_a_real_identifier`, and
//! `every_architect_binary_is_signable` in `tests/architect_release_12265.rs`.

/// The `trusty-architect` signable set: every `trusty-architect-*` binary
/// `cargo install trusty-architect` or its release archive places (#12265).
///
/// Why: same reason as [`CONSOLE_SET`](super::CONSOLE_SET) — no installed
/// trusty binary stays ad-hoc. The scheduler runs as the Architect's launchd
/// agent and spawns `claude`; a churning cdhash would re-prompt every grant it
/// is given.
/// Hardened Runtime: none of them loads a dylib, but none is tested under it,
/// so the set takes the explicit-only policy.
pub const ARCHITECT_SET: &str = "trusty-architect";

/// The architect set's `(binary, set, identifier)` rows, in signing-table order.
pub(super) const ARCHITECT_ROWS: &[(&str, &str, &str)] = &[
    // #12265: the trusty-architect set, scheduler first (the binary guidance
    // text names); the rest in trusty-common's ARCHITECT_BINARIES order.
    (
        "trusty-architect-sched",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-sched",
    ),
    (
        "trusty-architect-aliases",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-aliases",
    ),
    (
        "trusty-architect-brief-id",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-brief-id",
    ),
    // #12284 W2d: the build_pipeline port.
    (
        "trusty-architect-build-pipeline",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-build-pipeline",
    ),
    // #12333: cli-profile and dream-catchup (#12328) were not signed.
    (
        "trusty-architect-cli-profile",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-cli-profile",
    ),
    // #12282 W2b: the commit_hooks port.
    (
        "trusty-architect-commit-hooks",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-commit-hooks",
    ),
    (
        "trusty-architect-dashboard-db",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-dashboard-db",
    ),
    (
        "trusty-architect-dashboard-jsonl",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-dashboard-jsonl",
    ),
    (
        "trusty-architect-dashboard-updates",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-dashboard-updates",
    ),
    (
        "trusty-architect-dream-catchup",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-dream-catchup",
    ),
    (
        "trusty-architect-gh-session-track",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-gh-session-track",
    ),
    // #12291 W3c-3: the per-turn hooks binary.
    (
        "trusty-architect-hooks",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-hooks",
    ),
    (
        "trusty-architect-ids36",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-ids36",
    ),
    (
        "trusty-architect-il",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-il",
    ),
    (
        "trusty-architect-il-agent",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-il-agent",
    ),
    // #12294 W3e-1: the il jobs binary (ctx-watch).
    (
        "trusty-architect-il-jobs",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-il-jobs",
    ),
    // #12288: inbox (W2h inbox notify port).
    (
        "trusty-architect-inbox",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-inbox",
    ),
    // #12283 W2c: the instructions port.
    (
        "trusty-architect-instructions",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-instructions",
    ),
    (
        "trusty-architect-level-lint",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-level-lint",
    ),
    // #12300 W4c: the MCP bridge (architect-mcp.py port).
    (
        "trusty-architect-mcp",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-mcp",
    ),
    // #12287 W2g: the project_lifecycle port.
    (
        "trusty-architect-project-lifecycle",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-project-lifecycle",
    ),
    // #12281 W2a: the rc script port.
    (
        "trusty-architect-rc",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-rc",
    ),
    (
        "trusty-architect-replay",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-replay",
    ),
    (
        "trusty-architect-ruling-pack",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-ruling-pack",
    ),
    // #12286 W2f: the secondary-guard port.
    (
        "trusty-architect-secondary-guard",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-secondary-guard",
    ),
    // #12289 W3a-1: the session control port.
    (
        "trusty-architect-session",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-session",
    ),
    // #12279 W1b: the share_requests port.
    (
        "trusty-architect-share-requests",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-share-requests",
    ),
    (
        "trusty-architect-spec-drift-check",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-spec-drift-check",
    ),
    (
        "trusty-architect-stale-tasks",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-stale-tasks",
    ),
    (
        "trusty-architect-stalled-tasks",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-stalled-tasks",
    ),
    (
        "trusty-architect-state-archive",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-state-archive",
    ),
    (
        "trusty-architect-statusline-tee",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-statusline-tee",
    ),
    (
        "trusty-architect-task-wait-check",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-task-wait-check",
    ),
    (
        "trusty-architect-tasks", // #12292 W3d1
        ARCHITECT_SET,
        "com.trusty.trusty-architect-tasks",
    ),
    (
        "trusty-architect-usage",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-usage",
    ),
    (
        "trusty-architect-usage-probe",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-usage-probe",
    ),
    (
        "trusty-architect-verify-claim",
        ARCHITECT_SET,
        "com.trusty.trusty-architect-verify-claim",
    ),
];
