//! Record that a one-shot run ended by itself, from the pane it ran in (#13833).
//!
//! Why: a `tcode` run ends when its task ends, and a stopped session with no
//! recorded reason is auto-resumable, so the sweep ran the finished task
//! again. Only the pane shell knows how `tcode` exited, so the launch line
//! itself reports it: `tcode …; '<tm>' __run-finished "$?"`.
//! What: [`record_run_finished`] stamps the cause that [`run_end_cause`] gives
//! the exit status on the record named by `TM_MANAGED_SESSION_ID`, writing `sessions.json` directly so it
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

/// The cause to record for a `tcode` run that exited with `status`, if any.
///
/// Why: a run that ended by itself must never be started again by the sweep;
/// one that was cut off must be (#13833).
/// What: 0 is `Completed`; 3 (`RunFailure`), 5 (`DeadlineExceeded`) and 6
/// (`Partial`) of `trusty_code::run_task::ExitCode` are `EndedInError`. Any
/// other status, 128 + a signal included, is `None`. The numbers are copied:
/// this crate does not depend on trusty-code.
/// Test: `an_ended_with_error_exit_is_recorded_as_such`,
/// `a_cut_off_exit_records_nothing`.
pub fn run_end_cause(status: i32) -> Option<StopCause> {
    match status {
        0 => Some(StopCause::Completed),
        3 | 5 | 6 => Some(StopCause::EndedInError),
        _ => None,
    }
}

/// What [`record_run_finished`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunFinished {
    /// The record now carries the cause [`run_end_cause`] gave.
    Recorded,
    /// This exit status is no run end ([`run_end_cause`]); nothing was written.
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

/// Record that the run of session `id` ended with `exit_status`.
///
/// Why: see the module doc.
/// What: a status with no [`run_end_cause`] returns [`RunFinished::Failed`]
/// before the store is opened, so an interrupted run stays auto-resumable. Any
/// other loads `<data_dir>/sessions.json`, and on a non-terminal record whose
/// cause is `None` or `Unexpected` writes that cause and saves, then clears the
/// session's resume counter (#14317). A missing record is
/// [`StoreError::NotFound`].
/// Test: `a_cut_off_exit_records_nothing`, `a_zero_exit_records_completed`,
/// `a_finished_run_resets_the_total`,
/// `an_ended_with_error_exit_is_recorded_as_such`,
/// `a_finish_never_overrides_a_deliberate_stop`.
pub async fn record_run_finished(
    data_dir: &Path,
    id: &str,
    exit_status: i32,
) -> Result<RunFinished, RunFinishedError> {
    let Some(cause) = run_end_cause(exit_status) else {
        return Ok(RunFinished::Failed(exit_status));
    };
    let uuid = uuid::Uuid::parse_str(id.trim()).map_err(|_| RunFinishedError::BadId(id.into()))?;
    let id = ManagedSessionId(uuid);
    let mut store = SessionStore::load(data_dir).await?;
    let mut record = store.get(&id).await?;
    let open = matches!(record.stop_cause, None | Some(StopCause::Unexpected));
    if record.state.is_terminal() || !open {
        return Ok(RunFinished::Kept);
    }
    record.stop_cause = Some(cause);
    store.upsert(record).await?;
    // #14317: a finished run sets the automatic-resume total back, under the
    // counter lock the daemon also takes.
    super::resume_breaker::ResumeBreakerStore::load(data_dir)
        .await
        .note_operator_resume(&id)
        .await;
    Ok(RunFinished::Recorded)
}
