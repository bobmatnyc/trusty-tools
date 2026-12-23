//! A stop signal that arrives before `run_daemon` is listening (#10358).
//!
//! Why: the standby gate installs tokio's SIGTERM/SIGINT handlers, and tokio
//! never uninstalls them. After the gate returns, the default "die on SIGTERM"
//! is gone, and `run_daemon` registers its own listener only after the lock and
//! socket bind. A SIGTERM in that window (reap_orphans, config load, app state)
//! was swallowed, and the daemon ran until launchd's SIGKILL, with no flush.
//! What: [`EarlyStop`] is a latch. [`arm`] registers the signal handlers, then
//! spawns one task that waits for the signal and sets the process-wide latch;
//! `run_daemon` races [`wait`] against its own listener, so a stop that came
//! first still drains and flushes.
//! Test: `early_stop_tests` below (the latch); `tests/launchd_standby_10358.rs`
//! (SIGTERM during standby); `tests/early_stop_arm_13062.rs` (SIGTERM right
//! after `arm`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// A one-way latch: set once, read many times.
#[derive(Debug, Default)]
pub struct EarlyStop(AtomicBool);

impl EarlyStop {
    /// An unset latch.
    pub const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// Record that a stop was requested.
    pub fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether a stop was requested.
    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Resolve once the latch is set; immediately when it already is.
    pub async fn wait(&self) {
        while !self.is_set() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

static PROCESS: EarlyStop = EarlyStop::new();
static ARMED: AtomicBool = AtomicBool::new(false);

/// Install the SIGTERM/SIGINT handlers and start the task that latches the
/// first stop signal. Idempotent.
///
/// Why: see the module doc. A handler registered only when the spawned task
/// is first polled left a window after `arm` returned in which SIGTERM still
/// hit the default action and killed the standby (#13062). Must run on a
/// tokio runtime.
/// What: on the first call, registers both signal streams synchronously, logs
/// "stop handlers armed", then spawns a task that waits on them, logs which
/// signal arrived and sets the latch. On return the handlers are installed. If
/// registration fails, it warns and falls back to a task on
/// `trusty_common::shutdown_signal`, which registers lazily.
/// Test: `arm_registers_stop_handlers_before_it_returns`
/// (`tests/early_stop_arm_13062.rs`),
/// `sigterm_before_the_first_stop_poll_ends_the_standby`.
pub fn arm() {
    if ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    // #13062: register before returning, not on the task's first poll.
    match StopSignals::register() {
        Ok(signals) => {
            tracing::info!("early_stop: stop handlers armed (SIGTERM, SIGINT)");
            tokio::spawn(async move {
                signals.recv().await;
                PROCESS.set();
            });
        }
        Err(e) => {
            tracing::warn!(
                "early_stop: cannot register stop handlers up front: {e}; \
                 falling back to a lazily registered listener"
            );
            tokio::spawn(async {
                trusty_common::shutdown_signal().await;
                PROCESS.set();
            });
        }
    }
}

/// SIGTERM and SIGINT streams, registered when built rather than when polled.
#[cfg(unix)]
struct StopSignals {
    term: tokio::signal::unix::Signal,
    int: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl StopSignals {
    /// Register both handlers now; the process no longer dies on either.
    fn register() -> std::io::Result<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Self {
            term: signal(SignalKind::terminate())?,
            int: signal(SignalKind::interrupt())?,
        })
    }

    /// Resolve on the first SIGTERM or SIGINT delivered after `register`.
    async fn recv(mut self) {
        tokio::select! {
            _ = self.term.recv() => {
                tracing::info!("early_stop: received SIGTERM; latching the stop");
            }
            _ = self.int.recv() => {
                tracing::info!("early_stop: received SIGINT; latching the stop");
            }
        }
    }
}

/// Non-unix has no up-front registration; `arm` takes its fallback path.
#[cfg(not(unix))]
struct StopSignals;

#[cfg(not(unix))]
impl StopSignals {
    /// Always refuses, so `arm` uses `trusty_common::shutdown_signal`.
    fn register() -> std::io::Result<Self> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "up-front signal registration needs unix",
        ))
    }

    /// Never called: `register` never succeeds here.
    async fn recv(self) {}
}

/// Resolve once a stop signal has been latched by [`arm`]'s task.
pub async fn wait() {
    PROCESS.wait().await;
}

#[cfg(test)]
mod early_stop_tests {
    use super::EarlyStop;
    use std::time::Duration;

    /// Why: the whole fix is that a stop set BEFORE anyone waits is not lost.
    /// What: set first, then wait; the wait resolves at once.
    /// Test: itself.
    #[tokio::test]
    async fn a_stop_set_before_the_wait_is_not_lost() {
        let latch = EarlyStop::new();
        assert!(!latch.is_set());
        latch.set();
        tokio::time::timeout(Duration::from_secs(1), latch.wait())
            .await
            .expect("a latched stop must resolve the wait");
    }

    /// Why: an unset latch must not end the daemon.
    /// What: the wait stays pending while nothing is set.
    /// Test: itself.
    #[tokio::test]
    async fn an_unset_latch_keeps_waiting() {
        let latch = EarlyStop::new();
        let r = tokio::time::timeout(Duration::from_millis(200), latch.wait()).await;
        assert!(r.is_err(), "nothing was set; the wait must stay pending");
    }
}
