//! Retrying, on a later ask, the shared set's servers that did not connect
//! (#14134).
//!
//! Why: at login the ask daemons and trusty-memory start together; a
//! trusty-memory handshake that missed its bound left every ask of that
//! daemon without memory until a restart.
//! What: [`McpSlot`] holds the current set and a [`Backoff`] per server that
//! did not connect. [`AskEngine::retry_unconnected`] spawns only the servers
//! whose wait is over and folds the ones that connect into a new set; the
//! connected servers keep their clients.
//! Test: `crate::ask::tests::mcp_retry_tests`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::LoadedMcp;
use crate::ask::AskEngine;

/// When a server that did not connect is tried again, and the handshake bound.
///
/// Why: #14134 — a dead server must not slow every ask, so the wait doubles
/// from `first` to `cap`. Tests shorten all three.
/// What: the defaults are 30 s, 10 min and trusty-code's handshake bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpRetryPolicy {
    /// The wait after the failure at load.
    pub first: Duration,
    /// The longest wait between two attempts.
    pub cap: Duration,
    /// The per-server handshake bound of every load from a scoped file.
    pub handshake: Duration,
}

impl Default for McpRetryPolicy {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(30),
            cap: Duration::from_secs(600),
            handshake: trusty_code::mcp::spawn::HANDSHAKE_TIMEOUT,
        }
    }
}

/// The next attempt of one server and the wait that led to it.
#[derive(Debug, Clone, Copy)]
struct Wait {
    next_at: Instant,
    delay: Duration,
}

/// The retry schedule of the servers that did not connect.
///
/// Why: #14134 — at most one attempt per server per wait, and the wait
/// doubles after each failure, up to the cap.
/// What: a server with no entry gets one at `first` when it is first seen;
/// [`Backoff::due`] names the servers whose wait is over.
/// Test: `crate::ask::tests::mcp_retry_tests::the_wait_doubles_up_to_the_cap`.
#[derive(Debug)]
pub(in crate::ask) struct Backoff {
    policy: McpRetryPolicy,
    waits: HashMap<String, Wait>,
}

impl Backoff {
    /// A schedule with each of `failed` first due at `now + policy.first`.
    pub(in crate::ask) fn new(policy: McpRetryPolicy, failed: &[String], now: Instant) -> Self {
        let mut backoff = Self {
            policy,
            waits: HashMap::new(),
        };
        for name in failed {
            backoff.seed(name, now);
        }
        backoff
    }

    fn seed(&mut self, name: &str, now: Instant) {
        self.waits.entry(name.to_string()).or_insert(Wait {
            next_at: now + self.policy.first,
            delay: self.policy.first,
        });
    }

    /// The servers of `unconnected` whose wait is over at `now`.
    pub(in crate::ask) fn due(&mut self, unconnected: &[String], now: Instant) -> Vec<String> {
        for name in unconnected {
            self.seed(name, now);
        }
        unconnected
            .iter()
            .filter(|name| {
                self.waits
                    .get(name.as_str())
                    .is_some_and(|w| now >= w.next_at)
            })
            .cloned()
            .collect()
    }

    /// `name` failed again at `now`; returns the doubled, capped wait.
    pub(in crate::ask) fn failed(&mut self, name: &str, now: Instant) -> Duration {
        let (first, cap) = (self.policy.first, self.policy.cap);
        let wait = self.waits.entry(name.to_string()).or_insert(Wait {
            next_at: now,
            delay: first,
        });
        wait.delay = wait.delay.saturating_mul(2).min(cap);
        wait.next_at = now + wait.delay;
        wait.delay
    }

    /// `name` connected, or is no longer to be connected.
    pub(in crate::ask) fn settled(&mut self, name: &str) {
        self.waits.remove(name);
    }
}

/// One load of the shared set, widened in place by later retries.
///
/// Why: #14134 — the load's cell stays filled for the daemon's life; the
/// set inside it is what a retry replaces.
/// What: `current` is swapped only by the holder of `backoff`'s lock, so two
/// retries never race; an ask keeps the set it took until it ends.
pub struct McpSlot {
    current: std::sync::Mutex<Arc<LoadedMcp>>,
    backoff: tokio::sync::Mutex<Backoff>,
}

impl McpSlot {
    /// A slot over `loaded`, its unconnected servers first due after `policy.first`.
    pub(in crate::ask) fn new(loaded: LoadedMcp, policy: McpRetryPolicy) -> Self {
        let backoff = Backoff::new(policy, loaded.unconnected(), Instant::now());
        Self {
            current: std::sync::Mutex::new(Arc::new(loaded)),
            backoff: tokio::sync::Mutex::new(backoff),
        }
    }

    /// The current set.
    pub(in crate::ask) fn current(&self) -> Arc<LoadedMcp> {
        Arc::clone(&self.current.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// `name`'s next attempt and the wait that led to it; `None` when it has
    /// no entry or a retry holds the schedule.
    #[cfg(test)]
    pub(in crate::ask) fn wait_of(&self, name: &str) -> Option<(Instant, Duration)> {
        let backoff = self.backoff.try_lock().ok()?;
        backoff.waits.get(name).map(|w| (w.next_at, w.delay))
    }

    fn replace(&self, set: LoadedMcp) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(set);
    }
}

impl AskEngine {
    /// Retry the servers of `slot` whose backoff is over.
    ///
    /// Why: #14134 — a server that missed its handshake at load joins a
    /// later ask without a daemon restart.
    /// What: an ask that finds another retry running goes on with the current
    /// set. Otherwise it spawns only the due servers (the load's own WARN
    /// names each failure), folds the result into a new current set, and
    /// moves each failed server's wait on. A load refused outright is one
    /// WARN; the current set stays.
    /// Test: `crate::ask::tests::mcp_retry_tests::a_server_that_times_out_first_joins_a_later_ask`,
    /// `crate::ask::tests::mcp_retry_tests::a_dead_server_is_not_retried_before_its_wait`,
    /// `crate::ask::tests::mcp_retry_tests::a_connected_server_is_never_spawned_again`,
    /// `crate::ask::tests::mcp_retry_tests::concurrent_asks_run_one_retry`,
    /// `crate::ask::tests::mcp_retry_tests::a_refused_retry_keeps_the_set_and_doubles_the_wait`.
    pub(in crate::ask) async fn retry_unconnected(&self, slot: &McpSlot, project_root: &Path) {
        let Ok(mut backoff) = slot.backoff.try_lock() else {
            return;
        };
        let current = slot.current();
        let due = backoff.due(current.unconnected(), Instant::now());
        if due.is_empty() {
            return;
        }
        tracing::info!(servers = ?due, "mcp: retrying servers that did not connect");
        let retried = self.load_mcp(project_root, Some(&due)).await;
        let now = Instant::now();
        let retried = match retried {
            Ok(retried) => retried,
            Err(e) => {
                tracing::warn!(servers = ?due, error = %e, "mcp: retry refused; the ask keeps the connected servers");
                for name in &due {
                    backoff.failed(name, now);
                }
                return;
            }
        };
        let merged = current.merged_with(retried);
        for name in &due {
            let usable = merged
                .diagnostics()
                .statuses
                .iter()
                .any(|s| &s.name == name && s.usable);
            if usable {
                tracing::info!(server = %name, "mcp: server connected on retry");
                backoff.settled(name);
            } else if merged.unconnected().contains(name) {
                let wait = backoff.failed(name, now);
                tracing::info!(server = %name, next_in_secs = wait.as_secs(), "mcp: retry did not connect");
            } else {
                tracing::info!(server = %name, "mcp: server no longer to be connected; not retried");
                backoff.settled(name);
            }
        }
        slot.replace(merged);
    }
}
