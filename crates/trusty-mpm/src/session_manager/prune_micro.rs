//! The ephemeral sweep's in-flight `tcode-micro` exception (#13927).
//!
//! Why: split out of `prune.rs` to keep it under the 500-SLOC cap.
//! What: [`held_back`], the prune loop's liveness decision per record.
//! Test: `prune_micro_tests.rs`.

use tracing::warn;

use super::super::driver::ManagedTmuxDriver;
use super::super::manager::ManagedError;
use super::super::record::{ManagedSessionState, SessionRecord};
use super::{PruneFilter, is_running};

/// Whether a record is a `tcode-micro` run that may still be working (#13927).
///
/// Why: every micro record is ephemeral, and the ephemeral sweep passes
/// `include_active`, which skips the liveness probe; without this an in-flight
/// micro run was decommissioned mid-task.
/// What: `runtime == TcodeMicro` and `state` is `Active` or `Provisioning`.
/// Test: `the_ephemeral_sweep_spares_an_in_flight_micro_run`.
fn is_in_flight_micro(record: &SessionRecord) -> bool {
    record.runtime == crate::runtime::RuntimeKind::TcodeMicro
        && matches!(
            record.state,
            ManagedSessionState::Active | ManagedSessionState::Provisioning
        )
}

/// Whether the prune loop leaves `record` out of its targets.
///
/// Why: `ignore_liveness` skips the probe, but the ephemeral sweep must still
/// spare an in-flight micro run; and a probe that fails for that one record
/// must not abort the sweep of the others (#13927).
/// What: no probe → `Ok(false)`. Probed: a live session → `Ok(true)`. A probe
/// error on the micro exception (`ignore_liveness` set) is logged and reads
/// `Ok(true)`, skipping only that record; any other probe error propagates,
/// so the #5859 fail-closed abort is unchanged. A stale micro record with no
/// session, or a `Stopped` one, is still swept.
/// Test: `the_ephemeral_sweep_spares_an_in_flight_micro_run`,
/// `a_failed_micro_probe_skips_the_record_and_the_sweep_goes_on`,
/// `prune_refuses_when_the_tmux_probe_fails` (the unchanged abort).
pub(super) fn held_back(
    record: &SessionRecord,
    filter: PruneFilter,
    ignore_liveness: bool,
    tmux: &dyn ManagedTmuxDriver,
) -> Result<bool, ManagedError> {
    let micro_exception = matches!(filter, PruneFilter::Ephemeral) && is_in_flight_micro(record);
    if ignore_liveness && !micro_exception {
        return Ok(false);
    }
    match is_running(record, tmux) {
        Ok(live) => Ok(live),
        // #13927: a failed micro probe skips only that record (it may be live).
        Err(e) if ignore_liveness => {
            warn!(id = %record.id, "prune: micro liveness probe failed: {e}; skipping");
            Ok(true)
        }
        Err(e) => Err(e),
    }
}
