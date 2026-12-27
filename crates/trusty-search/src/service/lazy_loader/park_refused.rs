//! Why a park was refused, and how long a decommission park may take (#14094).
//!
//! Why: a park answered `bool`, so a refusal could not name what kept the
//! index loaded, and a caller could not tell a rescan from a reindex.
//! What: [`ParkRefused`] is every reason; [`UnloadLimits`] holds the two
//! deadlines of a decommission park.
//! Test: `service::server::project_park_decommission_tests`.

use std::time::Duration;

use tokio::time::Instant;

use crate::service::reindex::HeldIndex;

/// Why an index stayed loaded. The text completes "it could not be unloaded".
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ParkRefused {
    #[error("a request is loading it")]
    Loading,
    #[error("it was removed or replaced meanwhile")]
    Replaced,
    #[error("held by {0}")]
    Held(HeldIndex),
    #[error("its vector store could not be saved")]
    SaveFailed,
    /// The caller's own re-check, run right before the detach, said no.
    #[error("a reindex is running")]
    Rechecked,
    #[error("its corpus is still in use")]
    CorpusBusy,
    #[error("it has no registry row")]
    NoRow,
    #[error("its vector save took too long")]
    OutOfTime,
}

impl ParkRefused {
    /// The job that keeps the index loaded, when a job does.
    pub(crate) fn holder(&self) -> Option<&'static str> {
        match self {
            Self::Held(held) => Some(held.reason),
            Self::Rechecked => Some("reindex"),
            _ => None,
        }
    }

    /// Whether a watcher rescan is the only holder.
    pub(crate) fn is_rescan(&self) -> bool {
        matches!(self, Self::Held(held) if held.is_rescan())
    }
}

/// The two deadlines of one decommission park, both fixed when it starts.
///
/// Why: tm waits [`CALLER_BUDGET`] for the answer and never asks again, so a
/// park must not complete after that. Fixed instants also stop one rescan
/// after another from extending the wait.
/// Test: `back_to_back_rescans_do_not_extend_the_wait_14094`,
/// `a_park_past_its_detach_deadline_is_refused_14094`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnloadLimits {
    /// Up to here the park waits for a rescan to end.
    pub(crate) wait_until: Instant,
    /// From here on the index is no longer detached.
    pub(crate) detach_by: Instant,
}

/// tm's `CALL_TIMEOUT` (trusty-mpm `session_manager/index_shutdown.rs`).
const CALLER_BUDGET: Duration = Duration::from_secs(30);
/// How long a decommission park waits for a rescan.
const RESCAN_WAIT: Duration = Duration::from_secs(15);
/// The latest detach; the 5 s after [`RESCAN_WAIT`] are for the vector save.
const DETACH_WITHIN: Duration = Duration::from_secs(20);
/// How long a decommission park waits for the watcher to stop.
pub(crate) const WATCH_STOP_WAIT: Duration = Duration::from_secs(5);

// The steps after the detach must end inside the caller's budget.
const _: () = assert!(
    RESCAN_WAIT.as_secs() < DETACH_WITHIN.as_secs()
        && DETACH_WITHIN.as_secs()
            + super::park_close::PARK_CLOSE_WAIT.as_secs()
            + WATCH_STOP_WAIT.as_secs()
            < CALLER_BUDGET.as_secs()
);

impl UnloadLimits {
    /// The limits of a decommission park that starts now.
    pub(crate) fn decommission() -> Self {
        let now = Instant::now();
        Self {
            wait_until: now + RESCAN_WAIT,
            detach_by: now + DETACH_WITHIN,
        }
    }
}
