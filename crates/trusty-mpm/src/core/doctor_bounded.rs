//! A time bound for a doctor phase, with a timeout row in place of a hang (#11885).
//!
//! Why: `tm doctor` printed nothing for over two minutes on a host with many
//! worktrees. The worktree inventory and the machine-wide settings walk scale
//! with the host and had no bound, so the operator could not tell a slow check
//! from a hung command.
//! What: [`within`] awaits a phase for at most a limit and, when the limit is
//! hit, answers the [`timeout_row`] that names the check. The row is `Unknown`:
//! a probe that ran out of time learned nothing (#4005), so it is never a pass.
//! Test: `core::doctor_bounded::tests`.

use std::future::Future;
use std::time::Duration;

use super::doctor::{CheckStatus, DoctorCheck};

/// Await `phase` for at most `limit`.
///
/// Why (#11885): one slow phase must cost its own row, not the whole report.
/// What: `Ok` with the phase's output when it finishes in time; otherwise
/// `Err` with the [`timeout_row`] for `check`. The phase future is dropped on
/// expiry; work it already handed to the blocking pool keeps running there.
/// Test: `a_phase_that_never_finishes_yields_a_timeout_row`,
/// `a_phase_that_finishes_in_time_yields_its_output`.
pub async fn within<T>(
    check: &str,
    limit: Duration,
    phase: impl Future<Output = T>,
) -> Result<T, DoctorCheck> {
    tokio::time::timeout(limit, phase)
        .await
        .map_err(|_| timeout_row(check, limit))
}

/// The longest any one doctor row may run (#12403).
///
/// Why: `tm doctor` is held to 15 s in all. Its rows now run concurrently, so
/// the run costs about the slowest row; no row may hold it past this bound.
/// What: 8 s, the bound the worktree inventory already had (#12218).
/// Test: `the_row_budget_fits_the_doctor_budget`.
pub const ROW_BUDGET: Duration = Duration::from_secs(8);

/// [`within`] for a phase that is itself a row: the row, or the timeout row.
///
/// Why (#12403): the battery's slow rows are joined; each needs its own bound
/// so one slow `gh` call cannot hold the whole join.
/// Test: `a_row_past_its_limit_is_the_timeout_row`.
pub async fn row_within(
    check: &str,
    limit: Duration,
    row: impl Future<Output = DoctorCheck>,
) -> DoctorCheck {
    within(check, limit, row)
        .await
        .unwrap_or_else(|timeout| timeout)
}

/// [`row_within`] at [`ROW_BUDGET`] (#12403).
/// Test: `a_row_past_its_limit_is_the_timeout_row`.
pub async fn bounded(check: &str, row: impl Future<Output = DoctorCheck>) -> DoctorCheck {
    row_within(check, ROW_BUDGET, row).await
}

/// [`blocking_row`] at [`ROW_BUDGET`] (#12403).
/// Test: `a_panicked_blocking_row_is_unknown_not_ok`.
pub async fn blocking_within<F>(check: &str, probe: F) -> DoctorCheck
where
    F: FnOnce() -> DoctorCheck + Send + 'static,
{
    bounded(check, blocking_row(check, probe)).await
}

/// Run a synchronous row on the blocking pool (#12403).
///
/// Why: a synchronous row run inline holds the runtime thread, so the rows
/// joined beside it stop making progress and their timers cannot fire.
/// What: the row `probe` returns, or an `Unknown` row naming `check` when the
/// probe panicked — a probe that did not run has not passed (#4005).
/// Test: `a_blocking_row_returns_the_probes_row`,
/// `a_panicked_blocking_row_is_unknown_not_ok`.
pub async fn blocking_row<F>(check: &str, probe: F) -> DoctorCheck
where
    F: FnOnce() -> DoctorCheck + Send + 'static,
{
    match tokio::task::spawn_blocking(probe).await {
        Ok(row) => row,
        Err(e) => DoctorCheck::new(
            check,
            CheckStatus::Unknown,
            format!("the `{check}` probe did not run ({e}), so its state is not known"),
        ),
    }
}

/// The row a phase that ran out of time reports.
///
/// What: `Unknown`, naming `check` and the limit in whole seconds.
/// Test: `a_phase_that_never_finishes_yields_a_timeout_row`.
pub fn timeout_row(check: &str, limit: Duration) -> DoctorCheck {
    DoctorCheck::new(
        check,
        CheckStatus::Unknown,
        format!(
            "timed out: `{check}` did not finish within {}s, so its state is not known \
             (#11885); the other checks still ran",
            limit.as_secs()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A phase that never finishes ends at the limit with a row naming it.
    ///
    /// The outer guard is what turns a hang into a failure: with no bound in
    /// `within`, the pending phase holds the call until the guard fires.
    #[tokio::test]
    async fn a_phase_that_never_finishes_yields_a_timeout_row() {
        let limit = Duration::from_millis(50);
        let bounded = within("worktrees", limit, std::future::pending::<()>());
        let outcome = tokio::time::timeout(Duration::from_secs(10), bounded)
            .await
            .expect("`within` did not return at its limit: the phase is unbounded");

        let row = outcome.expect_err("a pending phase cannot finish");
        assert_eq!(row.name, "worktrees");
        assert_eq!(row.status, CheckStatus::Unknown);
        assert!(row.message.contains("timed out"), "{}", row.message);
        assert!(row.message.contains("`worktrees`"), "{}", row.message);
    }

    /// #12403: one row's bound leaves room under the 15 s doctor budget.
    #[test]
    fn the_row_budget_fits_the_doctor_budget() {
        assert!(ROW_BUDGET < Duration::from_secs(15), "{ROW_BUDGET:?}");
    }

    /// #12403: a row that never finishes is the timeout row at its limit.
    #[tokio::test]
    async fn a_row_past_its_limit_is_the_timeout_row() {
        let row = row_within(
            "issue_audit_recent",
            Duration::from_millis(50),
            std::future::pending::<DoctorCheck>(),
        );
        let row = tokio::time::timeout(Duration::from_secs(10), row)
            .await
            .expect("`row_within` did not return at its limit");
        assert_eq!(row.name, "issue_audit_recent");
        assert_eq!(row.status, CheckStatus::Unknown);
        assert!(row.message.contains("timed out"), "{}", row.message);
    }

    /// #12403: a probe that ran hands its row back unchanged.
    #[tokio::test]
    async fn a_blocking_row_returns_the_probes_row() {
        let row = blocking_row("egress_guard", || {
            DoctorCheck::new("egress_guard", CheckStatus::Ok, "registered")
        })
        .await;
        assert_eq!(row.status, CheckStatus::Ok);
        assert_eq!(row.message, "registered");
    }

    /// #12403: the error arm — a panicked probe is `Unknown`, never `Ok`.
    #[tokio::test]
    async fn a_panicked_blocking_row_is_unknown_not_ok() {
        let row = blocking_row("egress_guard", || panic!("probe failed")).await;
        assert_eq!(row.name, "egress_guard");
        assert_eq!(row.status, CheckStatus::Unknown);
        assert!(row.message.contains("did not run"), "{}", row.message);
    }

    /// A phase that finishes in time passes its output through unchanged.
    #[tokio::test]
    async fn a_phase_that_finishes_in_time_yields_its_output() {
        let outcome = within("worktrees", Duration::from_secs(10), async { 7 }).await;
        assert_eq!(outcome.ok(), Some(7));
    }
}
