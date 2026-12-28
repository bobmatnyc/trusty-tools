//! The doctor rows that run a synchronous subprocess, each bounded (#12689).
//!
//! Why: these rows ran inline on the battery's runtime thread with no bound, so
//! one hung `git`, `ps`, `sysctl` or `tmux` held `tm doctor` and every row
//! joined beside it.
//! What: [`subprocess_rows`] runs them concurrently. Each row's child is killed
//! at [`CHILD_BUDGET`] where the row owns the spawn; the output-style rows,
//! which reach `git` through `harness_root`, run on their own thread through
//! [`thread_within`]. A row that ran out of time is `Unknown`, never `Ok`.
//! Test: `run_doctor_returns_timeout_rows_when_git_ps_and_tmux_hang_12689`,
//! `run_doctor_in_a_project_returns_timeout_rows_when_git_hangs_12689`.

use std::path::Path;

use super::{
    check_ancestor_claude_md, check_bundled_asset_lag, check_live_maintenance_processes,
    check_maintenance_config, check_output_style, check_output_style_legacy_ids,
    check_output_style_staleness, check_pty_headroom, check_push_guard, check_scaffold_tracking,
    check_tmux_options,
};
use crate::core::doctor::DoctorCheck;
use crate::core::doctor_bounded::{
    CHILD_BUDGET, blocking_within, thread_within, unknown_on_timeout,
};
use crate::core::paths::FrameworkPaths;
use crate::core::savings_status::GroupBy;
use crate::daemon::doctor_savings_by::{BY_SUBAGENT, BY_TOOL, check_savings_by};

/// The bounded subprocess rows, each pushed where it always printed.
pub(super) struct SubprocessRows {
    /// `output_style`, `output_style_staleness`, `output_style_legacy_ids`.
    pub(super) output_style: [DoctorCheck; 3],
    /// `maintenance_processes` (`ps`).
    pub(super) maintenance_processes: DoctorCheck,
    /// `bundled_asset_lag` (`git`).
    pub(super) bundled_asset_lag: DoctorCheck,
    /// `tmux_options` (`tmux show-options`).
    pub(super) tmux_options: DoctorCheck,
    /// `tmux_priority` (`tmux`, `ps`).
    pub(super) tmux_priority: DoctorCheck,
    /// `pty_headroom` (`sysctl`).
    pub(super) pty_headroom: DoctorCheck,
    /// `scaffold_tracking` (`git ls-files`).
    pub(super) scaffold_tracking: DoctorCheck,
    /// `maintenance_config` (`git config` per base clone).
    pub(super) maintenance_config: DoctorCheck,
    /// `launchd_process_type` (`sysctl kern.boottime`).
    pub(super) launchd_process_type: DoctorCheck,
    /// #12849: `console_launchd`; #13141: `plan_runner` (both `launchctl
    /// print-disabled`, `print`).
    pub(super) launchd_jobs: [DoctorCheck; 2],
    /// `ancestor_claude_md` (`git rev-parse` through `harness_root`).
    pub(super) ancestor_claude_md: DoctorCheck,
    /// `push_guard` (`git config`, `git rev-parse`).
    pub(super) push_guard: DoctorCheck,
    /// `owner_config` (`harness_root`, then `git_origin`).
    pub(super) owner_config: DoctorCheck,
    /// #10973: `savings_by_tool`, `savings_by_subagent`. No subprocess: they
    /// parse up to 56 MiB of ledger, so they need the same bound.
    pub(super) savings: [DoctorCheck; 2],
}

/// `row` under one deadline at [`CHILD_BUDGET`] for every child it starts.
fn within_child_budget(row: impl FnOnce() -> DoctorCheck) -> DoctorCheck {
    let deadline = std::time::Instant::now() + CHILD_BUDGET;
    crate::core::bounded_proc::with_deadline(deadline, row)
}

/// `row` on the blocking pool, `Unknown` when one of its children timed out.
fn guarded(
    check: &'static str,
    row: impl FnOnce() -> DoctorCheck + Send + 'static,
) -> impl std::future::Future<Output = DoctorCheck> {
    blocking_within(check, move || unknown_on_timeout(check, row))
}

/// `row` on its own thread, `Unknown` when one of its children timed out.
fn threaded(
    check: &'static str,
    row: impl FnOnce() -> DoctorCheck + Send + 'static,
) -> impl std::future::Future<Output = DoctorCheck> {
    thread_within(check, move || unknown_on_timeout(check, row))
}

/// Run every subprocess row concurrently, each bounded (#12689).
///
/// What: see the module doc. `bundled_asset_lag` runs several `git` calls, so
/// one deadline at [`CHILD_BUDGET`] caps them all. Every row runs inside
/// [`unknown_on_timeout`], so a child killed at its budget makes the row
/// `Unknown`, never `Ok` or `Warn`.
/// Test: `run_doctor_returns_timeout_rows_when_git_ps_and_tmux_hang_12689`,
/// `run_doctor_in_a_project_returns_timeout_rows_when_git_hangs_12689`.
pub(super) async fn subprocess_rows(
    project_dir: Option<&Path>,
    repos_root: Option<&Path>,
    home: &Path,
    paths: &FrameworkPaths,
) -> SubprocessRows {
    let project = project_dir.map(Path::to_path_buf);
    let (p1, p2, p3, p4, p5, p6, p7) = (
        project.clone(),
        project.clone(),
        project.clone(),
        project.clone(),
        project.clone(),
        project.clone(),
        project.clone(),
    );
    let p8 = project;
    let (h1, h2, h3, h4, h5, h6) = (
        home.to_path_buf(),
        home.to_path_buf(),
        home.to_path_buf(),
        home.to_path_buf(),
        home.to_path_buf(),
        home.to_path_buf(),
    );
    let repos = repos_root.map(Path::to_path_buf);
    let agents_dir = crate::daemon::doctor_launchd_process_type::launch_agents_dir(home);
    let (r1, r2) = (paths.root.clone(), paths.root.clone()); // #10973
    let paths = paths.clone();
    let (
        style,
        staleness,
        legacy,
        maintenance,
        lag,
        options,
        priority,
        pty,
        scaffold,
        maintenance_config,
        launchd,
        console_launchd,
        plan_runner,
        ancestor,
        push_guard,
        owner_config,
        savings_by_tool,
        savings_by_subagent,
    ) = tokio::join!(
        threaded("output_style", move || check_output_style(
            p1.as_deref(),
            &h1
        )),
        threaded("output_style_staleness", move || {
            check_output_style_staleness(p2.as_deref(), &h2, &paths)
        }),
        threaded("output_style_legacy_ids", move || {
            check_output_style_legacy_ids(p3.as_deref(), &h3)
        }),
        guarded("maintenance_processes", check_live_maintenance_processes),
        guarded("bundled_asset_lag", move || {
            let deadline = std::time::Instant::now() + CHILD_BUDGET;
            crate::core::bounded_proc::with_deadline(deadline, || {
                check_bundled_asset_lag(p4.as_deref())
            })
        }),
        guarded("tmux_options", check_tmux_options),
        guarded(
            "tmux_priority",
            crate::daemon::doctor_tmux_priority::check_tmux_priority
        ),
        guarded("pty_headroom", check_pty_headroom),
        guarded("scaffold_tracking", move || check_scaffold_tracking(
            p5.as_deref()
        )),
        guarded("maintenance_config", move || {
            let deadline = std::time::Instant::now() + CHILD_BUDGET;
            crate::core::bounded_proc::with_deadline(deadline, || {
                check_maintenance_config(repos.as_deref())
            })
        }),
        guarded("launchd_process_type", move || {
            crate::daemon::doctor_launchd_process_type::check_launchd_process_type_in(&agents_dir)
        }),
        guarded(
            crate::daemon::doctor_console_launchd::CHECK_NAME,
            move || crate::daemon::doctor_console_launchd::check_console_launchd(&h5)
        ),
        // #13141: up to two `launchctl` calls, under one deadline.
        guarded(crate::daemon::doctor_plan_runner::CHECK_NAME, move || {
            within_child_budget(|| crate::daemon::doctor_plan_runner::check_plan_runner(&h6))
        }),
        guarded("ancestor_claude_md", move || {
            check_ancestor_claude_md(
                p6.as_deref(),
                Some(h4.as_path()),
                crate::core::trusty_tools_config::managed_claude_config_dir().as_deref(),
            )
        }),
        // #12689: both ran `git` inline with no bound; a timeout is Unknown.
        guarded("push_guard", move || {
            within_child_budget(|| check_push_guard(p7.as_deref()))
        }),
        guarded(super::doctor_owner_config::CHECK_NAME, move || {
            within_child_budget(|| super::doctor_owner_config::check_owner_config(p8.as_deref()))
        }),
        blocking_within(BY_TOOL, move || check_savings_by(&r1, GroupBy::Tool)),
        blocking_within(BY_SUBAGENT, move || {
            check_savings_by(&r2, GroupBy::Subagent)
        }),
    );
    SubprocessRows {
        output_style: [style, staleness, legacy],
        maintenance_processes: maintenance,
        bundled_asset_lag: lag,
        tmux_options: options,
        tmux_priority: priority,
        pty_headroom: pty,
        scaffold_tracking: scaffold,
        maintenance_config,
        launchd_process_type: launchd,
        launchd_jobs: [console_launchd, plan_runner],
        ancestor_claude_md: ancestor,
        push_guard,
        owner_config,
        savings: [savings_by_tool, savings_by_subagent],
    }
}
