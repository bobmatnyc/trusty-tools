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

/// The longest one doctor subprocess may run before it is killed (#12689).
///
/// Why: [`blocking_within`] ends the row at [`ROW_BUDGET`] but cannot stop the
/// child, and the runtime's drop then waits for the blocking task that holds
/// it. A child killed first ends that task.
/// What: 6 s, under [`ROW_BUDGET`], passed to
/// [`crate::core::bounded_proc::run_bounded`] at each doctor spawn site.
/// Test: `the_child_budget_ends_before_the_row_budget`.
pub const CHILD_BUDGET: Duration = Duration::from_secs(6);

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

/// [`blocking_row`] at [`ROW_BUDGET`] (#12403), run as a doctor row (#12689).
///
/// Why (#12689): the runtime's drop waits for every blocking task. A probe
/// here that reached `git` outside a row scope (`egress_guard` and
/// `startup_context` resolve the harness root and the owner's origin) paid
/// [`GIT_READ_BUDGET`] per call, so its task outlived the row by about 20 s
/// and held shutdown.
/// What: `probe` runs inside [`unknown_on_timeout`], so each `git` read gets
/// [`GIT_PROBE_BUDGET`], later reads after a timeout spawn nothing, and a
/// timeout makes the row `Unknown`.
/// Test: `a_panicked_blocking_row_is_unknown_not_ok`,
/// `a_blocking_row_whose_git_hangs_ends_at_the_probe_budget_12689`.
pub async fn blocking_within<F>(check: &str, probe: F) -> DoctorCheck
where
    F: FnOnce() -> DoctorCheck + Send + 'static,
{
    let name = check.to_owned();
    // #12689: row scope on the blocking thread itself, where `probe` runs.
    let row = move || unknown_on_timeout(&name, probe);
    bounded(check, blocking_row(check, row)).await
}

thread_local! {
    // #12689: set while a doctor row runs under [`unknown_on_timeout`].
    static ROW_SCOPE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // #12689: set when a child the row started was killed at its budget.
    static CHILD_TIMED_OUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // #12689: inside [`inline_rows`], whether a `git` read there has timed out.
    static INLINE_GIT_HUNG: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Run the battery's inline rows so a hung `git` costs them one probe budget
/// in all, not one per call (#12689).
///
/// Why: the rows the battery runs inline on its own thread reach `git`
/// through `harness_root` (skill tier, instruction fold, session scope) outside
/// any row, each at [`GIT_READ_BUDGET`]; with `git` hung they added up to 24 s.
/// What: runs `rows` as one doctor-row scope ([`GIT_PROBE_BUDGET`] per probe).
/// `hung` carries in whether an earlier inline segment saw `git` time out and
/// carries out whether this one did. Once it is set, every later
/// [`run_git_probe`] here answers `TimedOut` at once, which an
/// [`unknown_on_timeout`] row nested inside reads as its own timeout. The
/// previous thread marks are restored on exit. `rows` must not await.
/// Test: `inline_rows_pay_one_git_budget_then_short_circuit_12689`,
/// `run_doctor_in_a_project_returns_timeout_rows_when_git_hangs_12689`.
pub fn inline_rows<T>(hung: &mut bool, rows: impl FnOnce() -> T) -> T {
    let marks = RowMarks::enter(Some(*hung));
    let out = rows();
    *hung = INLINE_GIT_HUNG.with(std::cell::Cell::get) == Some(true);
    drop(marks);
    out
}

/// The thread's row marks before a scope, restored when the scope ends (#12689).
///
/// Why: a row that panics on a reused blocking-pool thread must not leave
/// `ROW_SCOPE`, `CHILD_TIMED_OUT` or `INLINE_GIT_HUNG` set for the next task.
/// What: [`RowMarks::enter`] sets the row scope, clears the timeout mark and,
/// for `Some`, sets the inline mark; `Drop` puts back the values it found,
/// on a normal return and while unwinding alike.
/// Test: `a_panicking_row_leaves_no_marks_behind_12689`.
struct RowMarks {
    scope: bool,
    timed_out: bool,
    inline: Option<Option<bool>>,
}

impl RowMarks {
    fn enter(inline: Option<bool>) -> Self {
        Self {
            scope: ROW_SCOPE.with(|s| s.replace(true)),
            timed_out: CHILD_TIMED_OUT.with(|t| t.replace(false)),
            inline: inline.map(|hung| INLINE_GIT_HUNG.with(|h| h.replace(Some(hung)))),
        }
    }
}

impl Drop for RowMarks {
    fn drop(&mut self) {
        if let Some(inline) = self.inline {
            INLINE_GIT_HUNG.with(|h| h.set(inline));
        }
        CHILD_TIMED_OUT.with(|t| t.set(self.timed_out));
        ROW_SCOPE.with(|s| s.set(self.scope));
    }
}

/// Run one doctor row so that any child it started past its budget makes the
/// row the [`timeout_row`] (#12689).
///
/// Why: a probe that maps a failed child to "nothing to check" or a default
/// reads as `Ok` or `Warn` when the child was only killed (Fail-Open Check).
/// What: marks this thread as inside a doctor row, which also selects the
/// bounded `git` probes in [`crate::core::harness_root`]; runs `row`; returns
/// the timeout row for `check` when [`run_child`] or a bounded probe timed
/// out, else the row. The previous marks are restored on exit.
/// Test: `a_row_whose_child_timed_out_is_unknown`,
/// `a_hung_git_probe_is_unobserved_within_its_budget_12689`.
pub fn unknown_on_timeout(check: &str, row: impl FnOnce() -> DoctorCheck) -> DoctorCheck {
    match in_row_scope(row) {
        (_, true) => timeout_row(check, CHILD_BUDGET),
        (out, false) => out,
    }
}

/// Run `row` as a doctor row: its output, and whether a child it started was
/// killed at its budget (#12689).
///
/// Why: a row that builds its answer after the probe (`session_names`) needs
/// the timeout mark without wrapping its probe in a `DoctorCheck`.
/// What: the scope [`unknown_on_timeout`] runs a row in; the caller turns a
/// `true` into the [`timeout_row`]. The previous marks are restored on exit.
/// Test: `a_row_whose_child_timed_out_is_unknown`,
/// `session_names_row_kills_a_hung_default_server_tmux_12689`.
pub fn in_row_scope<T>(row: impl FnOnce() -> T) -> (T, bool) {
    // #12689: restored by `Drop`, so a panicking row leaves no marks behind.
    let marks = RowMarks::enter(None);
    let out = row();
    let timed_out = row_timed_out();
    drop(marks);
    (out, timed_out)
}

/// Whether this thread is inside [`unknown_on_timeout`] (#12689).
/// Test: `a_hung_git_probe_is_unobserved_within_its_budget_12689`.
pub fn in_doctor_row() -> bool {
    ROW_SCOPE.with(std::cell::Cell::get)
}

/// Record that a child this row started was killed at its budget (#12689).
/// Test: `a_row_whose_child_timed_out_is_unknown`.
pub fn note_child_timeout() {
    CHILD_TIMED_OUT.with(|t| t.set(true));
}

/// Whether a child this row started has already timed out (#12689).
/// Test: `a_hung_git_probe_is_unobserved_within_its_budget_12689`.
pub fn row_timed_out() -> bool {
    CHILD_TIMED_OUT.with(std::cell::Cell::get)
}

/// [`crate::core::bounded_proc::run_bounded`] at [`CHILD_BUDGET`], noting a
/// timeout for [`unknown_on_timeout`] (#12689).
/// Test: `a_row_whose_child_timed_out_is_unknown`.
pub fn run_child(
    cmd: std::process::Command,
) -> Result<crate::core::bounded_proc::BoundedOutput, crate::core::bounded_proc::BoundedError> {
    let out = crate::core::bounded_proc::run_bounded(cmd, CHILD_BUDGET);
    if matches!(out, Err(crate::core::bounded_proc::BoundedError::TimedOut)) {
        note_child_timeout();
    }
    out
}

/// How long one short `git` read may run inside a doctor row (#12689).
///
/// Test: `a_hung_git_probe_is_unobserved_within_its_budget_12689`.
pub const GIT_PROBE_BUDGET: Duration = Duration::from_secs(3);

/// How long one short `git` read may run outside a doctor row (#12689).
///
/// Why: the launch and spawn paths share these reads. A budget well past a
/// healthy answer keeps a slow host from turning into a refused launch.
pub const GIT_READ_BUDGET: Duration = Duration::from_secs(10);

/// The budget [`run_git_probe`] gives a `git` read on this thread (#12689).
///
/// What: [`GIT_PROBE_BUDGET`] inside a doctor row, else [`GIT_READ_BUDGET`].
/// Test: `a_timed_out_origin_read_names_the_git_call_and_budget_12689`.
pub fn git_probe_budget() -> Duration {
    if in_doctor_row() {
        GIT_PROBE_BUDGET
    } else {
        GIT_READ_BUDGET
    }
}

/// Run one short `git` read with a budget, for every caller (#12689).
///
/// Why: `harness_root`, `push_guard` and `git_origin` each ran `git` with
/// `.output()` and no bound, so a hung `git` held `tm doctor` and every caller
/// sharing the helper. The `tmux` pane-pid read and the `ps` name reads in
/// [`crate::core::process`] had the same shape and take this bound too.
/// What: [`crate::core::bounded_proc::run_bounded`] with stdin closed, as
/// `.output()` had it, at [`GIT_PROBE_BUDGET`] inside a doctor row and
/// [`GIT_READ_BUDGET`] outside one. Inside a row, a timeout is noted for
/// [`unknown_on_timeout`], and once the row has a timeout no further probe
/// spawns: each answers `TimedOut` at once. A caller must treat every `Err` as
/// "not known", never as "unset".
/// Test: `a_hung_git_probe_is_unobserved_within_its_budget_12689`,
/// `run_doctor_in_a_project_returns_timeout_rows_when_git_hangs_12689`,
/// `session_names_row_kills_a_hung_ps_12689`.
pub fn run_git_probe(
    mut cmd: std::process::Command,
) -> Result<crate::core::bounded_proc::BoundedOutput, crate::core::bounded_proc::BoundedError> {
    use crate::core::bounded_proc::{BoundedError, run_bounded};
    let in_row = in_doctor_row();
    // #12689: an inline segment whose `git` already hung spawns no more.
    let inline_hung = INLINE_GIT_HUNG.with(|h| h.get() == Some(true));
    if in_row && (row_timed_out() || inline_hung) {
        note_child_timeout();
        return Err(BoundedError::TimedOut);
    }
    cmd.stdin(std::process::Stdio::null());
    let out = run_bounded(cmd, git_probe_budget());
    if in_row && matches!(out, Err(BoundedError::TimedOut)) {
        note_child_timeout();
        INLINE_GIT_HUNG.with(|h| {
            if h.get().is_some() {
                h.set(Some(true));
            }
        });
    }
    out
}

/// [`blocking_within`] for a probe whose child this crate cannot kill (#12689).
///
/// Why: a probe that spawns through a shared helper with no budget (the
/// `git rev-parse` behind `harness_root`) holds its blocking task until the
/// child exits, and the runtime's drop waits for that task.
/// What: `probe` runs on its own thread through
/// [`crate::core::tmux_server::bounded_call`] at [`CHILD_BUDGET`]; past it the
/// row is the [`timeout_row`] and the thread is left behind, so the blocking
/// task ends either way. The child itself is not killed.
/// Test: `a_thread_row_past_its_budget_is_the_timeout_row`.
pub async fn thread_within<F>(check: &'static str, probe: F) -> DoctorCheck
where
    F: FnOnce() -> DoctorCheck + Send + 'static,
{
    blocking_within(check, move || {
        crate::core::tmux_server::bounded_call(CHILD_BUDGET, probe)
            .unwrap_or_else(|| timeout_row(check, CHILD_BUDGET))
    })
    .await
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

    /// #12689 (Fail-Open Check): a row that read its killed child as "nothing
    /// to check" and said `Ok` is the timeout row instead.
    #[test]
    fn a_row_whose_child_timed_out_is_unknown() {
        let row = unknown_on_timeout("scaffold_tracking", || {
            note_child_timeout();
            DoctorCheck::new("scaffold_tracking", CheckStatus::Ok, "not applicable")
        });
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        assert!(row.message.contains("timed out"), "{}", row.message);
        let clean = unknown_on_timeout("scaffold_tracking", || {
            DoctorCheck::new("scaffold_tracking", CheckStatus::Ok, "fine")
        });
        assert_eq!(clean.status, CheckStatus::Ok, "{}", clean.message);
    }

    /// #12689 regression: in the battery's inline rows a hung `git` costs one
    /// [`GIT_PROBE_BUDGET`]; every later probe, in this segment, a nested row
    /// or the next segment, answers `TimedOut` at once and spawns nothing.
    #[test]
    fn inline_rows_pay_one_git_budget_then_short_circuit_12689() {
        let hung_child = || {
            let mut cmd = std::process::Command::new("sleep");
            cmd.arg("30");
            cmd
        };
        let mut hung = false;
        let started = std::time::Instant::now();
        let row = inline_rows(&mut hung, || {
            assert!(run_git_probe(hung_child()).is_err());
            assert!(run_git_probe(hung_child()).is_err());
            unknown_on_timeout("skill_project_tier", || {
                let _ = run_git_probe(hung_child());
                DoctorCheck::new("skill_project_tier", CheckStatus::Ok, "fallback")
            })
        });
        assert!(hung, "the timeout must carry out of the segment");
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        inline_rows(&mut hung, || assert!(run_git_probe(hung_child()).is_err()));
        let took = started.elapsed();
        assert!(took < GIT_PROBE_BUDGET + Duration::from_secs(2), "{took:?}");
        assert!(!in_doctor_row(), "the scope must be restored");
        assert_eq!(INLINE_GIT_HUNG.with(std::cell::Cell::get), None);
    }

    /// #12689 regression: a blocking row whose `git` hangs is `Unknown`, and
    /// its blocking task ends at [`GIT_PROBE_BUDGET`], not [`GIT_READ_BUDGET`]
    /// per call, so the runtime's drop does not wait on it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_blocking_row_whose_git_hangs_ends_at_the_probe_budget_12689() {
        let started = std::time::Instant::now();
        let row = blocking_within("egress_guard", || {
            for _ in 0..3 {
                let mut cmd = std::process::Command::new("sleep");
                cmd.arg("30");
                let _ = run_git_probe(cmd);
            }
            DoctorCheck::new("egress_guard", CheckStatus::Ok, "fallback")
        })
        .await;
        let took = started.elapsed();
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        assert!(took < GIT_PROBE_BUDGET + Duration::from_secs(2), "{took:?}");
    }

    /// #12689: a row that panics inside either scope leaves the thread's
    /// marks as it found them.
    #[test]
    fn a_panicking_row_leaves_no_marks_behind_12689() {
        let row = std::panic::catch_unwind(|| {
            unknown_on_timeout("output_style", || {
                note_child_timeout();
                panic!("probe panicked")
            })
        });
        assert!(row.is_err());
        let inline = std::panic::catch_unwind(|| {
            let mut hung = true;
            inline_rows(&mut hung, || panic!("inline row panicked"))
        });
        assert!(inline.is_err());
        assert!(!in_doctor_row(), "ROW_SCOPE left set");
        assert!(!row_timed_out(), "CHILD_TIMED_OUT left set");
        assert_eq!(INLINE_GIT_HUNG.with(std::cell::Cell::get), None);
    }

    /// #12689: a killed child ends its blocking task before the row times out.
    #[test]
    fn the_child_budget_ends_before_the_row_budget() {
        assert!(CHILD_BUDGET < ROW_BUDGET, "{CHILD_BUDGET:?}");
    }

    /// #12689: a probe that outlives the child budget is the timeout row, and
    /// the call returns at the budget, not when the probe does.
    #[tokio::test]
    async fn a_thread_row_past_its_budget_is_the_timeout_row() {
        let started = std::time::Instant::now();
        let row = thread_within("output_style", || {
            std::thread::sleep(CHILD_BUDGET * 2);
            DoctorCheck::new("output_style", CheckStatus::Ok, "late")
        })
        .await;
        assert!(
            started.elapsed() < CHILD_BUDGET * 2,
            "{:?}",
            started.elapsed()
        );
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        assert!(row.message.contains("timed out"), "{}", row.message);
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
