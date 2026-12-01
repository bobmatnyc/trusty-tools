//! Lifecycle supervisor for the `trusty-embedderd` sidecar process.
//!
//! Why: the `trusty-search` daemon owns the `trusty-embedderd` process when
//! running in the default auto-spawn mode. A sidecar that crashes must be
//! restarted automatically so searches degrade only momentarily rather than
//! permanently. This module encapsulates all spawn, restart, and shutdown
//! logic in one place so the rest of the daemon treats the embedder as a
//! stable `Arc<dyn EmbedderClient>` regardless of whether the underlying
//! sidecar has been restarted.
//!
//! What: `EmbedderSupervisor` spawns `trusty-embedderd --stdio`, passes the
//! resulting pipe handles to `StdioEmbedderClient`, and stores the resulting
//! client behind an `Arc<tokio::sync::RwLock<Arc<dyn EmbedderClient>>>`. A
//! detached background task (`start_supervisor_task`) watches the child via
//! `child.wait()`, and on any non-zero exit applies exponential back-off
//! before respawning up to `max_restarts` times.
//!
//! On respawn the supervisor atomically swaps in a fresh `StdioEmbedderClient`
//! so all subsequent embed calls automatically use the new process without any
//! restart logic at the call site.
//!
//! Wedged-but-alive detection (issues #1448/#1450): `child.wait()` alone only
//! detects a sidecar that has actually exited. A sidecar whose reader task
//! died unexpectedly, or whose process is alive but stuck (e.g. the CUDA
//! BFCArena stall from #1428, or a CoreML/ANE scheduling stall), never
//! satisfies `child.wait()`. The supervision loop additionally races
//! `StdioEmbedderClient::unhealthy_signal()` alongside `child.wait()`; when it
//! fires, the loop force-kills the (possibly still-running) child and treats
//! it exactly like a crash — same back-off, same respawn path.
//!
//! Cooperative shutdown (issue #2979): `start_supervisor_task` used to consume
//! `self` and return nothing, so `EmbedderSupervisor::shutdown()` — which also
//! consumes `self` — became permanently unreachable the moment a caller
//! detached the background task (the only way callers actually use this
//! type). trusty-search's idle-shutdown watchdog worked around this by
//! sending a raw SIGTERM/SIGKILL to the child's OS PID directly, bypassing the
//! supervisor entirely — but the supervision loop's `child.wait()` has no way
//! to tell that deliberate kill apart from a real crash, so it respawned the
//! sidecar the watchdog had just stopped. `start_supervisor_task` now returns
//! a [`SupervisorHandle`] whose `shutdown()` flips a `watch::Receiver<bool>`
//! the loop selects on (both while waiting on the child and during the
//! respawn back-off sleep); the loop observes the flag, kills and reaps the
//! child itself, clears the PID slot, and returns *without* ever entering the
//! crash-restart path — the intentional stop can never be misclassified.
//!
//! Graceful recycle (#9828): a fourth `select!` branch ticks every
//! `RecycleConfig::check_interval` and asks `supervisor_recycle` whether the
//! live sidecar crossed its footprint ceiling, maximum age, or maximum call
//! count. A recycle spawns the replacement first, swaps it in, then drains and
//! stops the old child; it never touches the crash counters or the back-off.
//!
//! Test: `supervisor_shutdown_kills_child`,
//! `supervisor_shutdown_handle_is_reachable_and_stops_child`,
//! `supervisor_intentional_shutdown_does_not_respawn`,
//! `stdio_eof_terminates_child`,
//! `supervisor_gives_up_after_max_restarts_flips_has_given_up` (PR #3560
//! HIGH fix) in this module's `tests` submodule.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::process::Child;
use tokio::sync::{RwLock, watch};

use super::{EmbedderClient, StdioEmbedderClient, spawn_retry};

// Config and batch-size tuning live in `supervisor_config.rs` (issue #3524
// slice 5 CI follow-up — split to stay under the 500-SLOC production cap).
// Re-exported here so `embedder_client::mod`'s `pub use supervisor::{...}`
// (and this module's own `supervisor_tests.rs`, via `use super::*;`) keep
// working unchanged; nothing outside `embedder_client` needs to know the
// config types moved.
#[path = "supervisor_config.rs"]
mod supervisor_config;
pub use supervisor_config::{
    DEFAULT_CUDA_SIDECAR_BATCH_CAP, SupervisorConfig, cuda_sidecar_batch_cap, sidecar_batch_size,
};

// #9828: binary discovery moved out to keep this file under the 500-SLOC cap.
#[path = "supervisor_locate.rs"]
mod supervisor_locate;
pub use supervisor_locate::locate_embedderd_binary;

// #9828: graceful recycle by footprint / age / call count.
#[path = "supervisor_recycle.rs"]
mod supervisor_recycle;
pub use supervisor_recycle::{
    FootprintSampler, RecycleClock, RecycleConfig, RecycleHooks, RecycleSnapshot, RecycleStats,
    RecycleTrigger, process_recycle_stats,
};
use supervisor_recycle::{
    REQUEUE_MARGIN, RecycleCtx, RecycleOutcome, RecycleWatch, TrackedClient, perform_recycle,
};

// #10207: the crash path's kill and the load-aware startup-probe timeout.
#[path = "supervisor_hard_limit.rs"]
mod supervisor_hard_limit;
use supervisor_hard_limit::{SpawnKind, kill_sidecar, startup_probe_timeout};

// ── Supervisor ───────────────────────────────────────────────────────────────

/// Supervisor for the `trusty-embedderd` sidecar process.
///
/// Why: the search daemon's embed calls go through
/// `Arc<RwLock<Arc<dyn EmbedderClient>>>`. The supervisor atomically swaps in
/// a fresh `StdioEmbedderClient` whenever the sidecar crashes and respawns,
/// so callers see uninterrupted service after a short respawn delay.
///
/// What: spawns the child with `--stdio` on construction (`spawn_stdio`).
/// `start_supervisor_task` detaches a background task that calls `child.wait()`
/// in a loop. On non-zero exit it applies exponential back-off, respawns, and
/// swaps the live client pointer. On `max_restarts` consecutive failures it
/// logs an error and stops trying.
///
/// `child_pid_slot` is an `Arc<AtomicU32>` shared with callers so they can
/// read the current OS PID of the sidecar without holding any lock. The slot
/// is updated to 0 whenever the sidecar exits and to the new PID whenever a
/// fresh process is spawned.
///
/// Test: `supervisor_spawns_mock_child_and_embeds`,
/// `supervisor_restarts_on_crash` (integration; requires the binary built).
pub struct EmbedderSupervisor {
    binary_path: PathBuf,
    /// The child handle — kept so `shutdown` can send SIGTERM.
    child: Arc<tokio::sync::Mutex<Option<Child>>>,
    /// Pointer shared with callers; swapped on each respawn.
    client_slot: Arc<RwLock<Arc<dyn EmbedderClient>>>,
    /// Current OS PID of the sidecar process. 0 = no live process.
    /// Shared with callers so they can read the PID without acquiring
    /// the child mutex (e.g. for RSS sampling in the reindex poller).
    child_pid_slot: Arc<AtomicU32>,
    /// Health receiver for the *currently live* client's reader task
    /// (issues #1448/#1450). `supervision_loop` races this alongside
    /// `child.wait()` and re-fetches a fresh receiver from each respawned
    /// client (see `StdioEmbedderClient::unhealthy_signal`).
    unhealthy_signal: watch::Receiver<bool>,
    /// Definitive "gave up permanently" flag (epic #3524 slice 6 PR-4
    /// follow-up, code-critic BLOCK on PR #3584). `false` for the entire
    /// supervised lifetime except the one instant `supervision_loop` decides
    /// `should_give_up` and is about to `return` without respawning — never
    /// set on a clean exit, an intentional `shutdown()`, or any ordinary
    /// respawn. See [`Self::terminated_signal`] for why callers need this
    /// distinct from `child_pid_slot` reading `0`.
    terminated: Arc<std::sync::atomic::AtomicBool>,
    config: SupervisorConfig,
    /// The live client with its call / in-flight counters (#9828).
    tracked: Arc<TrackedClient>,
    /// Footprint sampler, clock and counters for the recycle triggers (#9828).
    recycle_hooks: RecycleHooks,
}

impl EmbedderSupervisor {
    /// Spawn `trusty-embedderd --stdio` and return a `(supervisor, client_slot,
    /// child_pid_slot)` triple.
    ///
    /// Why: the caller keeps the `client_slot` behind an `Arc<RwLock<…>>` so
    /// `embed_batch` always reads the current live client. The supervisor keeps
    /// a clone of the same slot and swaps it on each respawn.
    /// `child_pid_slot` lets the caller sample the sidecar's OS PID for RSS
    /// monitoring (issue #282) without holding any mutex; the supervisor updates
    /// it automatically on spawn and exit.
    ///
    /// What: spawns the child with `Stdio::piped()` for both stdin and stdout,
    /// `Stdio::inherit()` for stderr (so the child's logs flow to the parent's
    /// stderr), and `kill_on_drop(true)` as a safety net.  Extracts the pipe
    /// handles, constructs `StdioEmbedderClient`, stores it in `client_slot`.
    /// Sets `child_pid_slot` to the fresh process's OS PID.
    ///
    /// Test: `supervisor_spawns_mock_child_and_embeds`.
    pub async fn spawn_stdio(
        binary_path: impl Into<PathBuf>,
        config: SupervisorConfig,
    ) -> Result<(Self, Arc<RwLock<Arc<dyn EmbedderClient>>>, Arc<AtomicU32>)> {
        let binary_path = binary_path.into();
        let (child, client) = spawn_child(&binary_path, &config, SpawnKind::First).await?;

        // Capture the health signal (#1448/#1450) before erasing `client`
        // into the `Arc<dyn EmbedderClient>` trait object below — the trait
        // itself has no notion of reader health, only `StdioEmbedderClient`
        // does.
        let tracked = TrackedClient::new(client);
        let unhealthy_signal = tracked.unhealthy_signal();

        // Capture the initial PID before moving `child` into the Arc<Mutex>.
        let initial_pid: u32 = child.id().unwrap_or(0);
        let child_pid_slot = Arc::new(AtomicU32::new(initial_pid));

        let client_slot: Arc<RwLock<Arc<dyn EmbedderClient>>> =
            Arc::new(RwLock::new(Arc::clone(&tracked) as Arc<dyn EmbedderClient>));
        let client_slot_clone = Arc::clone(&client_slot);
        let child_pid_slot_clone = Arc::clone(&child_pid_slot);

        let supervisor = Self {
            binary_path,
            child: Arc::new(tokio::sync::Mutex::new(Some(child))),
            client_slot,
            child_pid_slot,
            unhealthy_signal,
            terminated: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            config,
            tracked,
            recycle_hooks: RecycleHooks::default(),
        };

        Ok((supervisor, client_slot_clone, child_pid_slot_clone))
    }

    /// Replace the recycle footprint sampler, clock and counters (#9828).
    ///
    /// Why: tests feed a footprint and move time without a real leak or wait.
    /// What: must be called before [`Self::start_supervisor_task`].
    /// Test: `recycle_on_max_age_uses_the_injected_clock`.
    #[must_use]
    pub fn with_recycle_hooks(mut self, hooks: RecycleHooks) -> Self {
        self.recycle_hooks = hooks;
        self
    }

    /// Clone the definitive "gave up permanently" signal — must be called
    /// BEFORE [`Self::start_supervisor_task`] (which consumes `self`), the
    /// same way callers capture `child_pid_slot` from `spawn_stdio`'s return
    /// tuple before detaching.
    ///
    /// Why (epic #3524 slice 6 PR-4 follow-up, code-critic BLOCK on PR
    /// #3584): the swap-back watchdog originally inferred "the python sidecar
    /// is unrecoverably dead" from `child_pid_slot == 0` combined with
    /// `EmbedderStallTracker::recent_timeout_count() > 0`. That heuristic has
    /// a real false-positive window: an ordinary idle-shutdown ALSO zeroes
    /// the pid slot, and a stale non-zero timeout count left over from an
    /// earlier transient failure is never cleared by the idle-shutdown path
    /// (only a subsequent SUCCESSFUL embed clears it) — so a quiet period
    /// with zero further embed traffic after an idle-shutdown could
    /// satisfy the heuristic and permanently swap away a perfectly healthy
    /// backend. This method gives callers the actual, unambiguous signal
    /// instead: `true` if and only if the supervision loop itself decided to
    /// give up (exhausted `max_restarts` or a wedge-restart storm) — never
    /// true for a clean exit, an intentional `shutdown()`, or an ordinary
    /// respawn.
    /// What: clones and returns the `Arc<AtomicBool>` `supervision_loop` sets
    /// to `true` at the exact instant it decides `should_give_up` and returns
    /// without respawning.
    /// Test: `supervisor_terminated_signal_fires_after_exhausting_max_restarts`,
    /// `supervisor_terminated_signal_stays_false_on_intentional_shutdown`.
    pub fn terminated_signal(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.terminated)
    }

    /// Detach the supervisor background task.
    ///
    /// Why: the search daemon calls this once after `spawn_stdio` and then
    /// forgets about the supervisor — all restart logic runs in the background.
    /// Returning a [`SupervisorHandle`] (rather than nothing, as before issue
    /// #2979) is what makes cooperative shutdown reachable after detaching:
    /// the caller keeps the handle instead of losing all access to the
    /// (now-moved) supervisor.
    ///
    /// What: consumes `self` and spawns a Tokio task that races `child.wait()`
    /// against the live client's `unhealthy_signal` (#1448/#1450) and a
    /// shutdown flag (#2979) in a loop. On non-zero exit, or on an unhealthy
    /// signal (which force-kills the still-running child first): exponential
    /// back-off, respawn, swap in new client. On `max_restarts` consecutive
    /// failures: log ERROR and stop. On the returned handle's `shutdown()`:
    /// kill and reap the child, then stop — never respawn. `child_pid_slot` is
    /// updated to the new PID on each respawn and cleared to 0 when the
    /// sidecar exits for the last time.
    ///
    /// Test: `supervisor_restarts_on_crash`,
    /// `supervisor_shutdown_handle_is_reachable_and_stops_child`,
    /// `supervisor_intentional_shutdown_does_not_respawn`.
    pub fn start_supervisor_task(self) -> SupervisorHandle {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        // PR #3560 HIGH fix: a second one-way `watch` flag, flipped from
        // inside `supervision_loop` the moment its own `should_give_up`
        // check trips. `SupervisorHandle::has_given_up()` exposes this as a
        // non-blocking readback so callers (trusty-search's
        // `FallbackEmbedderAdapter`) can observe the supervisor's REAL
        // give-up ceiling instead of reconstructing an independent, faster-
        // firing proxy at the request layer. See `SupervisorHandle::has_given_up`.
        let (gave_up_tx, gave_up_rx) = watch::channel(false);
        let join = tokio::spawn(supervision_loop(
            self.binary_path,
            self.child,
            self.client_slot,
            self.child_pid_slot,
            self.unhealthy_signal,
            self.terminated,
            self.config,
            shutdown_rx,
            gave_up_tx,
            self.tracked,
            // The generation's age starts here, not when the task first runs.
            RecycleWatch::new(&self.recycle_hooks),
            self.recycle_hooks,
        ));
        SupervisorHandle {
            shutdown_tx,
            join,
            gave_up_rx,
        }
    }

    /// Terminate the sidecar and stop supervising.
    ///
    /// Why: clean shutdown path — sends SIGTERM to the child so it can flush
    /// any in-flight work and exit cleanly (the daemon's stdin-EOF handling
    /// provides a secondary signal).
    ///
    /// What: takes the `Child` out of the mutex, calls `child.kill()` (async
    /// SIGKILL on Unix if SIGTERM already happened, or sends SIGTERM on first
    /// call), then waits for it to exit.
    ///
    /// Test: `supervisor_shutdown_kills_child`.
    pub async fn shutdown(self) {
        let mut guard = self.child.lock().await;
        if let Some(mut child) = guard.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
            tracing::info!("EmbedderSupervisor: sidecar terminated on shutdown");
        }
    }
}

/// Cooperative shutdown handle for a detached supervision task (issue #2979).
///
/// Why: `start_supervisor_task` consumes `self`, so once a caller detaches
/// the background task it no longer holds an `EmbedderSupervisor` to call
/// `shutdown()` on — that method is unreachable from that point on. This
/// handle is the reachable replacement: it is returned BY
/// `start_supervisor_task`, so the caller always has a way to stop the
/// sidecar cooperatively, no matter how long ago it detached.
///
/// What: wraps the `watch::Sender<bool>` half of the shutdown flag the
/// supervision loop selects on, plus the loop's `JoinHandle` so `shutdown()`
/// can await confirmation that the child was actually killed and reaped
/// before returning — the same "confirmed dead" guarantee the old
/// self-consuming `shutdown()` gave callers who never detached.
///
/// Test: `supervisor_shutdown_handle_is_reachable_and_stops_child`,
/// `supervisor_intentional_shutdown_does_not_respawn`.
#[must_use = "dropping the handle without calling shutdown() leaves the \
              sidecar running in the background with no way to stop it \
              cooperatively later"]
pub struct SupervisorHandle {
    shutdown_tx: watch::Sender<bool>,
    join: tokio::task::JoinHandle<()>,
    /// One-way "the supervision loop has permanently given up respawning"
    /// flag (PR #3560 HIGH fix). See `has_given_up`.
    gave_up_rx: watch::Receiver<bool>,
}

impl SupervisorHandle {
    /// Cooperatively stop the supervised sidecar and its supervision loop.
    ///
    /// Why: replaces the out-of-band PID kill trusty-search's idle watchdog
    /// used before this fix (issue #2979) — that raw SIGTERM/SIGKILL raced
    /// `child.wait()` in the supervision loop, which had no way to
    /// distinguish an intentional stop from a crash and respawned the sidecar
    /// the caller had just stopped.
    ///
    /// What: flips the shared shutdown flag to `true` (a send on a channel
    /// with no live receiver — which only happens if the loop already exited
    /// on its own, e.g. a clean-exit or a crash-storm give-up — is harmless
    /// and ignored), then awaits the loop's `JoinHandle`. The loop observes
    /// the flag (see `supervision_loop`'s shutdown branches), kills the
    /// child, waits for it to exit, clears the PID slot, and returns without
    /// respawning. A join error (the task panicked) is logged, not
    /// propagated, since by definition the task — and therefore the sidecar
    /// it supervised — is gone either way.
    ///
    /// Test: `supervisor_shutdown_handle_is_reachable_and_stops_child`.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        if let Err(e) = self.join.await {
            tracing::warn!("EmbedderSupervisor: supervision task join error on shutdown: {e}");
        }
    }

    /// Non-blocking readback: has the supervision loop permanently given up
    /// respawning (crossed `max_restarts` on the crash-storm or wedge-storm
    /// counter — see `should_give_up`) and returned without a further
    /// restart? (PR #3560 HIGH fix.)
    ///
    /// Why: trusty-search's `FallbackEmbedderAdapter` previously approximated
    /// this by counting consecutive embed failures at the request layer —
    /// which, under the epic's own multi-flight design, could cross its
    /// threshold from several concurrent requests failing against one stale
    /// client during a SINGLE crash episode, well before the supervisor's own
    /// restart budget was exhausted. Exposing the supervisor's actual
    /// give-up decision as a signal callers can observe makes that decision
    /// exact, no matter how many requests happen to be in flight when a crash
    /// occurs.
    /// What: `true` once `supervision_loop`'s own `should_give_up` check
    /// trips and it returns without scheduling another respawn; `false`
    /// before that (including while mid-respawn or mid-backoff) and for the
    /// entire lifetime of a healthy or still-recovering sidecar. One-way —
    /// never resets back to `false`, matching the loop's own give-up
    /// semantics (a fresh `SupervisorHandle` only comes from a fresh
    /// `start_supervisor_task` call, i.e. a whole new supervision run).
    /// Test: `supervisor_gives_up_after_max_restarts_flips_has_given_up` in
    /// `supervisor_tests.rs`.
    pub fn has_given_up(&self) -> bool {
        *self.gave_up_rx.borrow()
    }
}

// ── Internal helpers ─────────────────────────────────────────────────────────

/// Spawn the sidecar and return the `(Child, StdioEmbedderClient)` pair.
///
/// Why: extracted so both the initial spawn and the respawn path call the same
/// code.
/// What: delegates command construction and the bounded ETXTBSY retry (#3570)
/// to `spawn_retry::spawn_embedderd`, then runs the startup probe, bounded by
/// `startup_probe_timeout` (#10207: load-scaled, respawns floored).
/// Test: called by `spawn_stdio` and the supervision loop.
pub(super) async fn spawn_child(
    binary_path: &Path,
    config: &SupervisorConfig,
    kind: SpawnKind,
) -> Result<(Child, StdioEmbedderClient)> {
    // Forward resolved ONNX batch size (issue #747 Fix C).
    if let Some(bs) = config.sidecar_batch_size {
        tracing::debug!(
            bs,
            "EmbedderSupervisor: forwarding TRUSTY_EMBED_BATCH_SIZE={bs}"
        );
    }

    // Command construction lives in `spawn_retry` to keep this file under the
    // 500-SLOC prod cap; the ETXTBSY policy it spawns through is the shared
    // `crate::spawn_retry` one (#5446, was #3570 / #1634).
    let mut child = spawn_retry::spawn_embedderd(binary_path, config)
        .await
        .with_context(|| {
            format!(
                "spawn trusty-embedderd --stdio from {}",
                binary_path.display()
            )
        })?;

    let stdin = child
        .stdin
        .take()
        .context("child stdin handle missing (expected Stdio::piped)")?;
    let stdout = child
        .stdout
        .take()
        .context("child stdout handle missing (expected Stdio::piped)")?;

    let client = StdioEmbedderClient::new(stdin, stdout);

    // Startup probe: send an empty embed request and wait up to
    // `startup_timeout_secs` for a response. An empty batch short-circuits
    // in `StdioEmbedderClient::embed_batch` before sending anything — we
    // need a real (non-empty) probe to verify the process is alive and
    // responding.
    //
    // We probe with a single known-innocuous text rather than a heavyweight
    // model call: the daemon's `BatchQueue` will embed it once and discard the
    // result. The cost is ~1 ONNX call on startup, which is negligible
    // compared to model-load time.
    let probe_timeout = startup_probe_timeout(config, kind);
    let probe_result = tokio::time::timeout(
        probe_timeout,
        client.embed_batch(vec!["trusty-embedderd startup probe".to_string()]),
    )
    .await;

    match probe_result {
        Ok(Ok(_)) => {
            tracing::info!(
                binary = %binary_path.display(),
                "EmbedderSupervisor: sidecar started and responding"
            );
        }
        Ok(Err(e)) => {
            anyhow::bail!("sidecar startup probe failed: {e}");
        }
        Err(_elapsed) => {
            anyhow::bail!(
                "sidecar did not respond within {:.0}s (TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS={}, \
                 scaled for host load)",
                probe_timeout.as_secs_f64(),
                config.startup_timeout_secs
            );
        }
    }

    Ok((child, client))
}

/// Why a process-exit wait and an unhealthy-signal wait produce different
/// restart handling: a clean exit (code 0) stops supervision entirely, but an
/// unhealthy signal never carries an exit code (the process may still be
/// running) and always means "force a restart".
enum RestartTrigger {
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
fn wedge_counter_should_reset(elapsed_since_last: Option<Duration>, reset_secs: u64) -> bool {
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
fn should_give_up(
    consecutive_failures: u32,
    consecutive_wedge_restarts: u32,
    max_restarts: u32,
) -> bool {
    consecutive_failures > max_restarts || consecutive_wedge_restarts > max_restarts
}

/// Background supervision loop.
///
/// Why: runs as a detached Tokio task so the parent daemon never blocks on it.
/// What: races `child.wait()` against `unhealthy_signal.changed()`
/// (#1448/#1450) and `shutdown_rx.changed()` (#2979) each iteration. A
/// process exit is handled as before (success → stop supervising; failure →
/// back-off + respawn). An unhealthy signal force-kills the still-running
/// child first, then falls into the same back-off + respawn path as a crash.
/// A shutdown signal kills and reaps the child itself and returns
/// immediately — it never enters the crash-restart path, so it can never be
/// misclassified as a failure and respawned. The respawn back-off sleep also
/// races the shutdown signal so a shutdown requested mid-backoff stops
/// promptly instead of waiting out the delay and respawning first. Exits when
/// the process exits cleanly (code 0), shutdown is requested, or when either
/// restart ceiling (`should_give_up`) is exceeded.
/// `child_pid_slot` is updated to the new PID after each successful respawn
/// and cleared to 0 when supervision terminates so RSS samplers stop sampling
/// a dead PID.
///
/// Restart-storm prevention (#1450 HIGH follow-up): `consecutive_wedge_restarts`
/// tracks wedge-triggered restarts specifically and — unlike
/// `consecutive_failures` — is NOT reset by an ordinary respawn-probe
/// success; it only resets once `wedge_counter_should_reset` observes
/// `config.wedge_reset_secs` of sustained health since the last wedge. Both
/// counters feed `should_give_up` and both drive the exponential back-off, so
/// a workload-deterministic wedge that recurs after every respawn eventually
/// trips `max_restarts` instead of cycling forever at a 1s backoff.
///
/// Both signal channels can also CLOSE — their senders drop without either
/// ever firing — and a closed `watch` channel is not an event: `changed()`
/// resolves `Ready(Err(_))` forever, so each branch must be excluded from the
/// `select!` rather than looped over. `shutdown_rx` latches `shutdown_closed`
/// (#3023); `unhealthy_signal` re-reads `has_changed()` each iteration
/// (#3026), because it is swapped for the new client's receiver on every
/// respawn and must start being watched again.
/// A recycle tick (#9828) that finds a trigger crossed is handled before the
/// crash counters: `perform_recycle` swaps in a fresh sidecar and the loop
/// continues, so a recycle can never escalate toward `max_restarts`. A
/// premature recycle or a failed replacement spawn backs off; an old sidecar
/// that exits during the replacement spawn goes down the crash path. A
/// footprint over the hard limit (#10207), seen on a tick or during a
/// replacement spawn, is a crash: killed, counted toward `max_restarts`, and
/// respawned with no back-off delay.
/// Test: `supervisor_restarts_on_crash`,
/// `hard_limit_kills_a_sidecar_whose_replacement_cannot_start`,
/// `repeated_hard_limit_breaches_give_up`,
/// `supervisor_intentional_shutdown_does_not_respawn`,
/// `recycle_on_footprint_ceiling_keeps_inflight_call_and_counts_no_failure`,
/// `supervisor_closed_unhealthy_signal_does_not_busy_spin`,
/// `supervisor_health_branch_is_live_again_after_respawn`.
/// Test-only iteration counter (issue #3023 regression test): bumped once per
/// `supervision_loop` pass so `supervisor_tests.rs` can assert the loop
/// blocks normally — rather than busy-spinning — once `shutdown_rx`'s sender
/// closes without a shutdown ever being requested. Compiled out entirely in
/// non-test builds.
#[cfg(test)]
pub(crate) static SUPERVISION_LOOP_ITERATIONS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

// Each parameter is a distinct piece of shared state this internal (private,
// not part of any public API) orchestration loop threads through — spawn
// target, live child/client slots, the two independent signal channels
// (unhealthy, shutdown), the one-way give-up signal (PR #3560 HIGH fix), the
// definitive terminated signal (epic #3524 slice 6 PR-4 follow-up, code-critic
// BLOCK on PR #3584), and config. Bundling them into a struct would not reduce
// complexity, only relocate it.
#[allow(clippy::too_many_arguments)]
async fn supervision_loop(
    binary_path: PathBuf,
    child_slot: Arc<tokio::sync::Mutex<Option<Child>>>,
    client_slot: Arc<RwLock<Arc<dyn EmbedderClient>>>,
    child_pid_slot: Arc<AtomicU32>,
    mut unhealthy_signal: watch::Receiver<bool>,
    terminated: Arc<std::sync::atomic::AtomicBool>,
    config: SupervisorConfig,
    mut shutdown_rx: watch::Receiver<bool>,
    gave_up_tx: watch::Sender<bool>,
    mut tracked: Arc<TrackedClient>,
    mut watch: RecycleWatch,
    hooks: RecycleHooks,
) {
    let mut consecutive_failures: u32 = 0;
    let mut consecutive_wedge_restarts: u32 = 0;
    let mut last_wedge_restart_at: Option<tokio::time::Instant> = None;
    // Issue #3635: mirrors `last_wedge_restart_at` for the crash-storm
    // counter. Set on every crash cycle (any `RestartTrigger`), regardless
    // of whether the respawn that follows successfully answers its own
    // startup probe — see the sustained-health reset check below and the
    // respawn-success arm, which deliberately no longer resets
    // `consecutive_failures` on its own.
    let mut last_failure_at: Option<tokio::time::Instant> = None;
    // Set once `shutdown_rx` observes its sender closed (issue #3023 HIGH):
    // `watch::Receiver::changed()` resolves `Ready(Err(_))` on every
    // subsequent poll once the sender drops without ever calling
    // `.shutdown()`, so leaving that `select!` branch active would busy-spin
    // this loop for the remaining lifetime of the child. Once set, the
    // shutdown branches below are permanently excluded from the `select!` —
    // supervision continues via `child.wait()` / `unhealthy_signal` only.
    let mut shutdown_closed = false;
    // #9828: recycle check cadence; off when every trigger is 0. Floored so a
    // hand-built zero interval cannot panic `interval_at`.
    let recycle_on = config.recycle.enabled();
    let every = config.recycle.effective_check_interval();
    let mut recycle_tick = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    recycle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        #[cfg(test)]
        SUPERVISION_LOOP_ITERATIONS.fetch_add(1, AtomicOrdering::Relaxed);

        // Reset the wedge-restart escalation counter once sustained health
        // has been observed since the last wedge — see `wedge_counter_should_reset`.
        if wedge_counter_should_reset(
            last_wedge_restart_at.map(|t| t.elapsed()),
            config.wedge_reset_secs,
        ) {
            tracing::info!(
                "EmbedderSupervisor: {}s without a further wedge — resetting wedge-restart \
                 escalation counter (was {consecutive_wedge_restarts})",
                config.wedge_reset_secs,
            );
            consecutive_wedge_restarts = 0;
            last_wedge_restart_at = None;
        }

        // #3026: `watch::Receiver::changed()` resolves `Ready(Err(_))` on
        // every poll once the last sender drops, and an immediately-ready
        // future never yields to the scheduler — so an `Err` arm that loops
        // back around (what this branch used to do) re-enters the `select!`,
        // wins it again instantly, and busy-spins a tokio worker for the
        // remaining lifetime of the child. Same hazard #3023 fixed for
        // `shutdown_rx`. Reading `has_changed()` first excludes the branch
        // from the `select!` before its future is ever polled, so a closed
        // channel costs zero extra iterations and supervision continues via
        // `child.wait()` / `shutdown_rx` alone.
        //
        // Recomputed each iteration rather than latched in a
        // `shutdown_closed`-style flag: `shutdown_rx`'s sender lives for the
        // whole supervision, but `unhealthy_signal` is REPLACED by the newly
        // spawned client's receiver after every successful respawn (see the
        // respawn arm below). A latched flag would keep the branch disabled
        // across that swap, so the replacement sidecar's health would never
        // be watched and a wedged one would never be restarted.
        let unhealthy_open = unhealthy_signal.has_changed().is_ok();

        // Race the child actually exiting against the live client reporting
        // itself unhealthy (#1448/#1450) — whichever happens first drives
        // this iteration.
        let trigger = {
            let mut guard = child_slot.lock().await;
            match guard.as_mut() {
                Some(child) => {
                    tokio::select! {
                        wait_result = child.wait() => match wait_result {
                            Ok(status) => RestartTrigger::ProcessExit(status),
                            Err(e) => {
                                tracing::error!("EmbedderSupervisor: wait() failed: {e}");
                                child_pid_slot.store(0, AtomicOrdering::Release);
                                return;
                            }
                        },
                        changed = unhealthy_signal.changed(), if unhealthy_open => {
                            if changed.is_err() {
                                // The sender closed while we were parked here.
                                // A closed channel is NOT a health event — the
                                // sidecar may still be running fine — so keep
                                // supervising via `child.wait()`. The
                                // `unhealthy_open` guard above reads `false` on
                                // the next pass, so this arm runs at most once
                                // per receiver rather than spinning (#3026).
                                tracing::debug!(
                                    "EmbedderSupervisor: unhealthy_signal channel closed \
                                     without firing — continuing to watch child.wait()"
                                );
                                continue;
                            }
                            RestartTrigger::Unhealthy
                        }
                        changed_result = shutdown_rx.changed(), if !shutdown_closed => {
                            // Sender (SupervisorHandle) dropped without ever
                            // calling `.shutdown()` — permanently disable this
                            // branch (see `shutdown_closed` above) instead of
                            // looping back into an immediately-ready `Err`
                            // forever (issue #3023 HIGH).
                            let Ok(()) = changed_result else {
                                shutdown_closed = true;
                                continue;
                            };
                            if !*shutdown_rx.borrow() {
                                // Spurious wake with the flag still false —
                                // nothing to do, keep watching the child.
                                continue;
                            }
                            // Cooperative shutdown (issue #2979): kill and reap
                            // the child ourselves and return directly — this
                            // path never touches `RestartTrigger`, so it can
                            // never be misclassified as a crash and respawned,
                            // unlike the old out-of-band PID kill it replaces.
                            tracing::info!(
                                "EmbedderSupervisor: shutdown requested — stopping the \
                                 sidecar and supervision loop (no respawn)"
                            );
                            if let Err(e) = child.start_kill() {
                                tracing::warn!(
                                    "EmbedderSupervisor: start_kill on shutdown failed \
                                     (may have already exited): {e}"
                                );
                            }
                            let _ = child.wait().await;
                            child_pid_slot.store(0, AtomicOrdering::Release);
                            return;
                        }
                        _ = recycle_tick.tick(), if recycle_on => {
                            let pid = child_pid_slot.load(AtomicOrdering::Acquire);
                            match watch.due(&config.recycle, &hooks, pid, &tracked) {
                                Some(RecycleTrigger::HardFootprint) => {
                                    RestartTrigger::HardFootprint(watch.trigger_footprint_mb())
                                }
                                Some(reason) => RestartTrigger::Recycle(reason),
                                None => continue,
                            }
                        }
                    }
                }
                None => {
                    // CI follow-up, PR #3560 (see `RestartTrigger::RespawnFailed`):
                    // this is NOT necessarily an explicit shutdown — the
                    // `Unhealthy` branch below can leave the slot empty
                    // after a wedge-kill, and if the respawn attempt that
                    // followed then failed, there is nothing left to
                    // re-observe via `child.wait()` next time around (unlike
                    // a plain process-exit crash, whose dead `Child` stays
                    // in the slot). Treat an empty slot as another
                    // crash-cycle rather than assuming shutdown.
                    child_pid_slot.store(0, AtomicOrdering::Release);
                    RestartTrigger::RespawnFailed
                }
            }
        };

        // #9828: a recycle swaps in a fresh sidecar first, then drains and
        // stops the old one. It never touches the crash counters or back-off.
        let trigger = if let RestartTrigger::Recycle(reason) = trigger {
            let ctx = RecycleCtx {
                binary_path: &binary_path,
                config: &config,
                hooks: &hooks,
                child_slot: &child_slot,
                client_slot: &client_slot,
                child_pid_slot: &child_pid_slot,
                shutdown_rx: &shutdown_rx,
                footprint_mb: watch.trigger_footprint_mb(),
            };
            // #9828: premature recycles and failed spawns back off; an old
            // sidecar that exited mid-spawn is left for the crash path.
            let mut over_hard_limit = None;
            tracked = match perform_recycle(ctx, reason, tracked).await {
                RecycleOutcome::Swapped(fresh) => {
                    unhealthy_signal = fresh.unhealthy_signal();
                    watch.after_swap(&config.recycle, &hooks);
                    fresh
                }
                RecycleOutcome::SpawnFailed(kept) => {
                    watch.after_spawn_failure(&config.recycle, &hooks);
                    kept
                }
                RecycleOutcome::OldExited(kept) => kept,
                // #10207: the old sidecar crossed the hard limit mid-spawn.
                RecycleOutcome::HardLimit(kept, mb) => {
                    over_hard_limit = Some(mb);
                    kept
                }
            };
            let Some(mb) = over_hard_limit else {
                continue;
            };
            RestartTrigger::HardFootprint(Some(mb))
        } else {
            trigger
        };

        // Issue #3635: apply the SAME sustained-health gate to the
        // crash-storm counter that `wedge_counter_should_reset` already
        // applies to `consecutive_wedge_restarts` — a respawn's own startup
        // probe succeeding says nothing about whether the process
        // immediately crashes again (see the respawn-success arm below,
        // which deliberately no longer resets `consecutive_failures` on its
        // own).
        //
        // Deliberately evaluated HERE — right after `trigger` resolves —
        // rather than mirroring the wedge check's placement at the very top
        // of the loop (before the blocking `select!` above). The wedge
        // check's elapsed time is measured relative to `last_wedge_restart_at`
        // as of the START of this iteration, i.e. BEFORE the (potentially
        // long) wait for the next trigger — so a genuinely long healthy
        // interval that elapses DURING that wait is invisible to a
        // before-the-wait check; it would only be credited on the iteration
        // AFTER this one, one full crash-cycle too late; the crash that just
        // arrived after a real recovery window would still be counted
        // against the stale, un-reset value. Evaluating after the wait
        // instead measures the elapsed time up to the instant THIS trigger
        // actually fired, so a crash arriving after a genuine
        // `wedge_reset_secs`-long recovery is correctly treated as a fresh
        // episode instead of escalating a stale streak.
        // NOTE: no companion `last_failure_at = None` here (unlike the wedge
        // check above) — the trigger just resolved above IS itself the next
        // failure/crash cycle, so the unconditional `last_failure_at =
        // Some(...)` a few lines below (alongside `consecutive_failures +=
        // 1`) always overwrites it before it would ever be read again; this
        // reset treats the current trigger as crash #1 of a fresh episode
        // rather than an escalation of the prior one.
        if wedge_counter_should_reset(
            last_failure_at.map(|t| t.elapsed()),
            config.wedge_reset_secs,
        ) {
            tracing::info!(
                "EmbedderSupervisor: {}s without a further crash — resetting crash-storm \
                 escalation counter (was {consecutive_failures})",
                config.wedge_reset_secs,
            );
            consecutive_failures = 0;
        }

        let is_wedge_restart = matches!(trigger, RestartTrigger::Unhealthy);
        let is_hard_kill = matches!(trigger, RestartTrigger::HardFootprint(_));

        match trigger {
            RestartTrigger::ProcessExit(exit_status) => {
                child_pid_slot.store(0, AtomicOrdering::Release);
                if exit_status.success() {
                    tracing::info!(
                        "EmbedderSupervisor: sidecar exited cleanly — stopping supervision"
                    );
                    return;
                }
                tracing::warn!(
                    "EmbedderSupervisor: sidecar exited with {:?} (failure #{}/{})",
                    exit_status.code(),
                    consecutive_failures + 1,
                    config.max_restarts,
                );
            }
            RestartTrigger::Unhealthy => {
                consecutive_wedge_restarts += 1;
                last_wedge_restart_at = Some(tokio::time::Instant::now());
                tracing::warn!(
                    "EmbedderSupervisor: sidecar client reported unhealthy (reader task \
                     died, or accumulating call timeouts indicate a wedged process) — \
                     forcing restart (failure #{}/{}, wedge-restart #{}/{})",
                    consecutive_failures + 1,
                    config.max_restarts,
                    consecutive_wedge_restarts,
                    config.max_restarts,
                );
                // The process may still be running (that's the whole point of
                // this signal) — force it down before respawning.
                kill_sidecar(&child_slot, &child_pid_slot, "wedged").await;
            }
            // #10207: a crash for `max_restarts`, never a wedge restart.
            RestartTrigger::HardFootprint(mb) => {
                // #12387: record before `kill_sidecar` clears the pid slot.
                let old_pid = child_pid_slot.load(AtomicOrdering::Acquire);
                hooks.stats.record_hard_kill(old_pid, mb);
                tracing::warn!(
                    "EmbedderSupervisor: killed the sidecar over its hard footprint limit \
                     (failure #{}/{})",
                    consecutive_failures + 1,
                    config.max_restarts,
                );
                // #12349: a batch the kill cuts off waits for the respawn.
                let wait = startup_probe_timeout(&config, SpawnKind::Respawn) + REQUEUE_MARGIN;
                tracked.mark_killed(wait);
                kill_sidecar(&child_slot, &child_pid_slot, "over-limit").await;
            }
            // Handled (and `continue`d) above.
            RestartTrigger::Recycle(_) => continue,
            RestartTrigger::RespawnFailed => {
                tracing::warn!(
                    "EmbedderSupervisor: previous respawn attempt failed with no live \
                     child left to observe — retrying (failure #{}/{})",
                    consecutive_failures + 1,
                    config.max_restarts,
                );
            }
        }

        consecutive_failures += 1;
        // Issue #3635: stamp the crash cycle so the sustained-health reset
        // check at the top of the loop has something to measure against —
        // set for every trigger type that reaches this point (process-exit
        // failure, unhealthy/wedge, or a failed respawn observed as
        // `RespawnFailed`), mirroring `last_wedge_restart_at`.
        last_failure_at = Some(tokio::time::Instant::now());

        if should_give_up(
            consecutive_failures,
            consecutive_wedge_restarts,
            config.max_restarts,
        ) {
            tracing::error!(
                "EmbedderSupervisor: exceeded max_restarts={} ({}) — giving up. \
                 Set TRUSTY_EMBEDDERD_MAX_RESTARTS to increase the limit, or \
                 TRUSTY_EMBEDDERD_WEDGE_RESET_SECS if wedges are recurring faster \
                 than the sustained-health reset window.",
                config.max_restarts,
                if consecutive_wedge_restarts > config.max_restarts {
                    "wedge-restart storm — recurring despite successful respawns"
                } else {
                    "process-exit crash storm"
                },
            );
            // PR #3560 HIGH fix: flip the one-way give-up signal so callers
            // (e.g. trusty-search's `FallbackEmbedderAdapter`) can observe
            // the REAL give-up ceiling instead of an independently-counted
            // proxy. `send` on a channel with no live receiver is harmless.
            let _ = gave_up_tx.send(true);
            // #12349: a batch waiting on a killed sidecar fails now, with why.
            tracked.abandon("the supervisor gave up respawning the sidecar");
            // The definitive "gave up permanently" signal (epic #3524 slice 6
            // PR-4 follow-up) — set ONLY on this exact path, never on a clean
            // exit or an intentional shutdown. See `terminated_signal`'s doc
            // for why callers need this instead of inferring death from
            // `child_pid_slot == 0` alone.
            terminated.store(true, AtomicOrdering::Release);
            return;
        }

        // Exponential back-off: 1s, 2s, 4s, …, capped at backoff_max_secs.
        // A wedge-triggered restart backs off against its own (non-resetting)
        // counter so a recurring wedge escalates delay across cycles instead
        // of returning to 1s every time the respawn probe itself succeeds.
        let backoff_attempt = if is_wedge_restart {
            consecutive_wedge_restarts
        } else {
            consecutive_failures
        };
        let delay_secs = (1u64 << backoff_attempt.min(16)).min(config.backoff_max_secs);
        // #10207: the respawn right after a hard kill is not delayed.
        let delay_secs = if is_hard_kill { 0 } else { delay_secs };
        tracing::info!(
            "EmbedderSupervisor: restarting sidecar in {delay_secs}s (attempt \
             {consecutive_failures}{})",
            if is_wedge_restart {
                format!(", wedge-triggered, wedge-restart #{consecutive_wedge_restarts}")
            } else {
                String::new()
            },
        );
        // Race the back-off delay against shutdown (issue #2979) so a
        // shutdown requested while a respawn is pending stops immediately
        // instead of waiting out the delay and respawning anyway.
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {}
            // Closed (`Err`) means the sender dropped without a shutdown
            // request ever firing — `changed()` resolves `Ready(Err(_))`
            // immediately, so left unguarded this branch would win the race
            // every time and skip the intended back-off delay, respawning
            // immediately on every subsequent pass (issue #3023 MEDIUM).
            // Disable the branch and honor the full delay here instead;
            // `Ok(())` with the flag still false is a spurious wake — do
            // nothing and fall through to the respawn below either way.
            changed_result = shutdown_rx.changed(), if !shutdown_closed => {
                match changed_result {
                    Err(_) => {
                        shutdown_closed = true;
                        tokio::time::sleep(Duration::from_secs(delay_secs)).await;
                    }
                    Ok(()) if *shutdown_rx.borrow() => {
                        tracing::info!(
                            "EmbedderSupervisor: shutdown requested during respawn \
                             back-off — stopping without respawn"
                        );
                        child_pid_slot.store(0, AtomicOrdering::Release);
                        return;
                    }
                    Ok(()) => {}
                }
            }
        }

        // Respawn.
        match spawn_child(&binary_path, &config, SpawnKind::Respawn).await {
            Ok((new_child, new_client)) => {
                // Publish the new PID before swapping the client so any
                // RSS sampler that wakes up after the swap sees a valid PID.
                let new_pid = new_child.id().unwrap_or(0);

                // Capture the new client's health signal (#1448/#1450) before
                // erasing it into the trait object below, and start watching
                // it on the next loop iteration.
                let fresh = TrackedClient::new(new_client);
                unhealthy_signal = fresh.unhealthy_signal();

                // Swap the live client so subsequent embed calls use the new
                // sidecar. Callers hold `Arc<RwLock<Arc<dyn EmbedderClient>>>`;
                // they `.read().clone()` to get a current handle per call, so
                // this write is seen by the very next embed call.
                {
                    let mut client_guard = client_slot.write().await;
                    *client_guard = Arc::clone(&fresh) as Arc<dyn EmbedderClient>;
                }
                // #12349: a batch the last kill cut off is re-sent to `fresh`.
                tracked.hand_off(Arc::clone(&fresh) as Arc<dyn EmbedderClient>);
                // #9828: a crash respawn also starts a new recycle generation.
                tracked = fresh;
                watch.reset(&hooks);

                // Store the new child in the slot.
                {
                    let mut child_guard = child_slot.lock().await;
                    *child_guard = Some(new_child);
                }

                // #12387: name it on a hard-kill record before publishing.
                hooks.stats.record_respawn(new_pid);
                // Publish the PID after the child handle is in place.
                child_pid_slot.store(new_pid, AtomicOrdering::Release);

                // Issue #3635: `consecutive_failures` is deliberately NOT
                // reset here. A respawn's own startup probe succeeding says
                // nothing about whether the process crashes again
                // immediately — that was the exact bug (a crash-loop that
                // reliably re-answers its probe never escalated past
                // `max_restarts`). Like `consecutive_wedge_restarts`, it is
                // reset ONLY by the sustained-health gate at the top of the
                // loop, once `config.wedge_reset_secs` have elapsed since the
                // last crash (`last_failure_at` / `wedge_counter_should_reset`).
                tracing::info!(
                    "EmbedderSupervisor: sidecar restarted successfully (pid={new_pid})"
                );
            }
            Err(e) => {
                tracing::error!("EmbedderSupervisor: respawn failed: {e:#}");
                // Count the failed spawn itself as another failure.
            }
        }
    }
}

// Tests are in a sibling file to keep this file under its allowlist budget.
// The submodule can access private items via `super::` (Rust child-module rule).
#[cfg(test)]
#[path = "supervisor_tests.rs"]
mod tests;

// #9828: graceful-recycle tests (footprint ceiling, max age, max calls, and
// the footprint-read-failure arm) against a real mock child.
#[cfg(all(test, unix))]
#[path = "supervisor_recycle_tests.rs"]
mod recycle_tests;
