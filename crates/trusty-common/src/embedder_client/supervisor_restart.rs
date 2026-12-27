//! Restart triggers and the pure give-up / counter-reset decisions of the supervision loop.
// See #12387: split from `supervisor.rs` for the 500-SLOC cap.

use std::time::Duration;

use super::RecycleTrigger;

/// Why a process-exit wait and an unhealthy-signal wait produce different
/// restart handling: an exit has already ended the process, whatever its code
/// (#13576, #13581), but an unhealthy signal carries no exit code (the process
/// may still be running) and means "kill it, then restart".
pub(super) enum RestartTrigger {
    /// `child.wait()` resolved — the process actually exited.
    ProcessExit(std::process::ExitStatus),
    /// `unhealthy_signal` fired (#1448/#1450) — reader died or the sidecar
    /// was judged wedged. The child may still be alive and must be killed.
    Unhealthy,
    /// No live child was found in `child_slot` (CI follow-up, PR #3560): the
    /// PREVIOUS iteration's respawn attempt itself failed after an
    /// `Unhealthy`-triggered kill had already taken the old (dead) child out
    /// of the slot — see that branch's `guard.take()`. Unlike a plain
    /// process-exit crash, whose already-dead `Child` is left in the slot
    /// and gets re-observed by `child.wait()` on the very next iteration
    /// (that re-observation is what turns "the respawn itself failed" into
    /// another counted failure), a wedge-kill leaves nothing behind to
    /// re-observe. Before this fix, hitting an empty slot here was
    /// unconditionally treated as "an explicit shutdown must have cleared
    /// it" and the loop returned immediately — silently abandoning the
    /// crash-restart path (and, critically, `should_give_up`/`gave_up_tx`)
    /// without ever giving up. That reasoning no longer holds: neither the
    /// cooperative shutdown path (`shutdown_rx`, handled inside the
    /// `Some(child)` arm above) nor the self-consuming `EmbedderSupervisor::
    /// shutdown()` (mutually exclusive with this loop even running) ever
    /// clears `child_slot` to `None` while this loop is live — only the
    /// `Unhealthy` branch's kill does. So an empty slot here can only mean
    /// "the last respawn failed"; treat it as one more crash-cycle instead.
    RespawnFailed,
    /// #9828: a recycle trigger crossed. Never a failure: handled before the
    /// crash counters and back-off are touched.
    Recycle(RecycleTrigger),
    /// #10207: the footprint crossed the hard limit. A crash: counted toward
    /// `max_restarts` (never as a wedge), respawned with no back-off delay.
    /// #12387: carries the footprint (MB) that crossed the limit.
    HardFootprint(Option<u64>),
}

// ── Wedge-restart-storm prevention (#1450 HIGH follow-up) ──────────────────
//
// A workload-deterministic wedge (the sidecar reliably wedges again shortly
// after every respawn because the WORKLOAD — not the process — triggers the
// stall) previously never escalated: `consecutive_failures` reset to 0 on
// every successful respawn (the respawn *probe* itself succeeds), so the
// detect(90s)→kill→backoff→reset→re-wedge cycle repeated forever without ever
// tripping `max_restarts`. `consecutive_wedge_restarts` is a second counter,
// tracked alongside `consecutive_failures` in `supervision_loop`, that is
// reset ONLY after sustained real-world health — never by an ordinary
// respawn-probe success. The pure function below implements its reset
// decision so that logic is unit-testable without driving the full async
// supervision loop.
//
// Issue #3635: `consecutive_failures` itself had exactly the same hole the
// paragraph above describes for `consecutive_wedge_restarts` — it was reset
// unconditionally on ANY successful respawn probe, so a process that
// reliably answers its startup probe and then immediately crashes again (a
// crash-loop-after-successful-probe pattern) could never escalate it past
// `max_restarts`: every crash was wiped by the next "successful" respawn
// before it could count. `supervision_loop` now applies the SAME
// `wedge_counter_should_reset` gate to `consecutive_failures`, keyed off a
// second `last_failure_at` timestamp updated on every crash cycle regardless
// of trigger type — mere respawn-probe success no longer resets it; only
// `config.wedge_reset_secs` of sustained health since the last crash does.

/// Decide whether a restart-escalation counter should reset.
///
/// Why: extracted as a pure function (no I/O, no locking, no `Instant::now()`
/// call) so the reset decision is directly unit-testable. Shared by BOTH
/// escalation counters in `supervision_loop` — `consecutive_wedge_restarts`
/// (its original use, #1450 HIGH follow-up) and, since issue #3635,
/// `consecutive_failures` — the sustained-health gate is identical for both:
/// mere respawn-probe success is never sufficient on its own.
/// What: `true` iff a prior restart happened (`elapsed_since_last` is `Some`)
/// and at least `reset_secs` have elapsed since then. `None` (no prior
/// restart of that kind this supervision run) never resets — there is
/// nothing to reset.
/// Test: `wedge_counter_should_reset_*` in `supervisor_tests.rs`.
pub(super) fn wedge_counter_should_reset(
    elapsed_since_last: Option<Duration>,
    reset_secs: u64,
) -> bool {
    match elapsed_since_last {
        Some(elapsed) => elapsed >= Duration::from_secs(reset_secs),
        None => false,
    }
}

/// Decide whether the supervisor should give up (stop respawning).
///
/// Why: extracted as a pure function so the "storm" ceiling check — which now
/// considers TWO independent counters instead of one — is directly
/// unit-testable. Either counter alone exceeding `max_restarts` is
/// sufficient: an ordinary crash storm (`consecutive_failures`) or a wedge
/// storm that keeps recurring despite each individual respawn's startup
/// probe succeeding (`consecutive_wedge_restarts`).
/// What: `consecutive_failures > max_restarts || consecutive_wedge_restarts >
/// max_restarts`.
/// Test: `should_give_up_*` in `supervisor_tests.rs`.
pub(super) fn should_give_up(
    consecutive_failures: u32,
    consecutive_wedge_restarts: u32,
    max_restarts: u32,
) -> bool {
    consecutive_failures > max_restarts || consecutive_wedge_restarts > max_restarts
}
