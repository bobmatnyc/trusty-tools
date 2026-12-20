//! Record that a one-shot run finished, from the pane it ran in (#13833).
//!
//! Why: a `tcode` run ends when its task ends, and a stopped session with no
//! recorded reason is auto-resumable, so the sweep ran the finished task
//! again. Only the pane shell knows how `tcode` exited, so the launch line
//! itself reports it: `tcode … && '<tm>' __run-finished 0`.
//! What: [`record_run_finished`] stamps [`StopCause::Completed`] on the record
//! named by `TM_MANAGED_SESSION_ID`, writing `sessions.json` directly so it
//! works with the daemon down. The record's state is left alone: the
//! runtime-exit reaper or boot reconcile moves it to `Stopped` and keeps the
//! cause.
//! Test: `run_finished_tests.rs`.

use std::path::Path;

use thiserror::Error;

use super::record::{ManagedSessionId, StopCause};
use super::store::{SessionStore, StoreError};

/// The hidden `tm` verb the `tcode` launch line ends with.
pub const RUN_FINISHED_VERB: &str = "__run-finished";

/// What [`record_run_finished`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunFinished {
    /// The record now carries [`StopCause::Completed`].
    Recorded,
    /// The run exited with this non-zero status, so nothing was written.
    Failed(i32),
    /// The record is terminal, or a stop someone asked for (or a parked
    /// resume) already explains it; nothing was written.
    Kept,
}

/// Why [`record_run_finished`] could not run.
#[derive(Debug, Error)]
pub enum RunFinishedError {
    /// `TM_MANAGED_SESSION_ID` is not a session id.
    #[error("not a managed session id: '{0}'")]
    BadId(String),
    /// The store could not be read or written, or holds no such record.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Record that the run of session `id` finished with `exit_status`.
///
/// Why: see the module doc.
/// What: a non-zero status returns [`RunFinished::Failed`] before the store is
/// opened, so a failed or interrupted run stays auto-resumable. Status 0 loads
/// `<data_dir>/sessions.json`, and on a non-terminal record whose cause is
/// `None` or `Unexpected` writes `Completed` and saves. A missing record is
/// [`StoreError::NotFound`].
/// Test: `a_non_zero_exit_records_nothing`, `a_zero_exit_records_completed`,
/// `a_finish_never_overrides_a_deliberate_stop`.
pub async fn record_run_finished(
    data_dir: &Path,
    id: &str,
    exit_status: i32,
) -> Result<RunFinished, RunFinishedError> {
    if exit_status != 0 {
        return Ok(RunFinished::Failed(exit_status));
    }
    let uuid = uuid::Uuid::parse_str(id.trim()).map_err(|_| RunFinishedError::BadId(id.into()))?;
    let mut store = SessionStore::load(data_dir).await?;
    let mut record = store.get(&ManagedSessionId(uuid)).await?;
    let open = matches!(record.stop_cause, None | Some(StopCause::Unexpected));
    if record.state.is_terminal() || !open {
        return Ok(RunFinished::Kept);
    }
    record.stop_cause = Some(StopCause::Completed);
    store.upsert(record).await?;
    Ok(RunFinished::Recorded)
}
