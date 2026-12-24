//! `tm doctor` — the standalone, one-shot diagnostic (#6336).
//!
//! Why: doctor used to be a daemon round-trip. `CommandExecutor` called
//! `GET /api/v1/doctor`, so when the daemon was not running the command printed
//! `doctor failed: daemon unreachable: …` and ran none of the 27 purely local
//! checks — the exact moment an operator most needs a diagnostic is the moment
//! it refused to produce one. Doctor never needed the daemon for those checks:
//! they read the filesystem, `gh`, launchd, and this process's own binary.
//! What: builds a READ-ONLY [`SessionManager`] over the on-disk session store,
//! runs [`run_doctor_for_manager`] in-process — the same battery
//! `GET /api/v1/doctor` serves — then appends the daemon-reachability row
//! (`doctor_daemon_row`) and, only when a daemon actually answered, the two
//! client-side checks that reason about that answer: `doctor_stale` (#2332) and
//! `doctor_orphan` (#4230). It never starts, restarts, or requires a daemon.
//! This lives beside `misc` rather than inside it because `misc.rs` had 24 SLOC
//! of headroom under the 500-SLOC production cap.
//! Test: `tests/tm_doctor_standalone.rs` drives the real binary against an
//! address nothing listens on.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use trusty_mpm::core::doctor::{CheckStatus, DoctorCheck, DoctorReport};
use trusty_mpm::core::paths::FrameworkPaths;
use trusty_mpm::daemon::doctor::run_doctor_for_manager;
use trusty_mpm::session_manager::real_tmux::{NoopTmuxDriver, RealTmuxDriver};
use trusty_mpm::session_manager::{ManagedTmuxDriver, SessionManager};

use super::doctor_daemon_row::{self, DaemonReachability};

/// `doctor` subcommand — run and print the full system diagnostic.
///
/// Why: a misconfigured trusty-mpm stack fails confusingly; `tm doctor` runs
/// every health probe in one command and prints a formatted verdict so the
/// operator can confirm — or fix — a broken install at a glance. It is a
/// one-shot CLI diagnostic: it never runs inside the daemon, and a missing
/// daemon costs it exactly one row rather than the whole report (#6336).
/// What: runs the check battery in-process via [`local_report`], prints the
/// [`project_header`] line naming the project it checked (#10565), one
/// status-tagged line per check, appends the daemon rows from
/// [`daemon_rows`], the `fleet_seed_wiring` row (#11058) and the `gcloud_auth` row (#8371, which spawns `gcloud`
/// only under `--network`), the `hook-interpreter` and `notify-supervisor-asset`
/// rows over the machine-wide settings list (#10263), the `notification_hook`
/// row over the managed settings (#10885), and folds every status
/// into one overall verdict, then prints the once-per-release whats-new
/// notice (#11003). #10973: `--json` prints the same rows as one JSON document
/// instead ([`ReportRows`]). The exit code comes from [`report_exit`]: 1 on a FAIL
/// verdict for a plain report (#12475). When
/// `prune_stale_skills` is set (hidden `--prune-stale-skills` flag), also runs
/// `prune_stale_skills_locally` as a manual troubleshooting escape hatch —
/// normal operation cleans up pre-rename `mpm-*` skill directories
/// automatically and silently via the one-time
/// `core::stale_skills::run_stale_mpm_skills_migration_once` migration at `tm`
/// startup (#1905), so this flag should rarely be needed.
/// Test: `cli_parses_doctor` / `cli_parses_doctor_prune_stale_skills` cover
/// parsing; `tm_doctor_reports_every_local_check_with_no_daemon` covers the
/// daemonless path end to end; `tm_doctor_never_spawns_gcloud_without_network`
/// covers the opt-in gate; `tm_doctor_names_the_cwd_project_it_checked`,
/// `tm_doctor_dir_names_the_target_project_not_the_cwd` and
/// `tm_doctor_fix_dry_run_names_the_project_it_checked` cover the project
/// line; the stale-daemon comparison logic is covered by
/// `core::version_staleness`'s own unit tests.
pub(crate) async fn doctor(
    daemon: &trusty_mpm::client::DaemonClient,
    flags: &crate::cli::DoctorFlags,
) -> anyhow::Result<()> {
    // #7757: resolve before printing anything, so a bad `--dir` fails closed.
    let project_dir = resolve_project_dir(flags.dir.as_deref())?;

    // #11885: the header prints before the battery runs, so a slow run is
    // visibly running rather than silent.
    // #10973: `--json` prints one document at the end, so no text goes out.
    let mut rows = ReportRows::new(flags.json);
    if !flags.json {
        println!("trusty-mpm doctor");
        // #10565: name the project every project-scoped row below was read from.
        println!(
            "{}",
            project_header(project_dir.as_deref(), flags.dir.is_some())
        );
    }
    // #12403: the battery, the daemon rows and the settings walk run together;
    // the walk alone used to add its whole 20 s bound after the battery.
    let (report, daemon_checks, hook_rows) = tokio::join!(
        local_report(project_dir.as_deref()),
        daemon_rows(daemon),
        hook_interpreter_rows_within(project_dir.clone(), SETTINGS_WALK_TIMEOUT),
    );
    // #12403: the walk may still hold a blocking thread; exit without waiting.
    let report = match report {
        Ok(report) => report,
        Err(e) => exit_now(Err(e)),
    };
    rows.extend(report.checks);
    rows.extend(daemon_checks);
    // #10215: where this session's builds land, read from its own environment.
    let session_target =
        super::doctor_session_target_dir::session_target_dir_row(project_dir.as_deref());
    rows.push(session_target);
    // #8692: a raw cargo the lease cannot refuse, in a shared target directory.
    let raw_cargo = super::doctor_raw_cargo::raw_cargo_row(project_dir.as_deref());
    rows.push(raw_cargo);
    // #11058: a kept core fleet script lacking this release's sibling wiring.
    let wiring = match dirs::home_dir() {
        Some(home) => super::fleet::seed_wiring_doctor_row(&home),
        None => DoctorCheck::new(
            super::fleet::SEED_WIRING_CHECK,
            CheckStatus::Unknown,
            "no home directory, so the recorded Architects cannot be read",
        ),
    };
    rows.push(wiring);
    // See G0b auto-setup: read-only; spawns nothing.
    if let Some(env) = super::auto_setup::Env::live() {
        rows.extend(super::auto_setup::doctor_rows(&env));
    }
    // Issue-injection scan: issue prompt-injection positives in the last 7 days; reads the local log.
    if let Some(root) = super::issue::injection::scan_root() {
        let check = trusty_mpm::core::issue_scan::report::doctor_row(&root, chrono::Utc::now());
        rows.push(check);
    }
    // #8371: opt-in; without `--network` this spawns nothing.
    let gcloud = super::doctor_gcloud::gcloud_auth_row(flags.network).await;
    rows.push(gcloud);
    // #10263: bare-script hook commands, over the list `--fix` repairs.
    rows.extend(hook_rows);
    // #10885: the probe `--fix --only notification_hook` plans with; a config
    // that does not parse is Unknown, never the defaults.
    if let (Some(dir), Some(home)) = (
        trusty_mpm::core::trusty_tools_config::managed_claude_config_dir(),
        dirs::home_dir(),
    ) {
        let check = trusty_mpm::core::standalone::hooks::notification::notification_hook_row(
            &dir.join("settings.json"),
            None,
            // #11821 P3: the configured config dir.
            &trusty_mpm::core::config_base::framework_root_under(&home),
        );
        rows.push(check);
    }

    let overall = match rows.finish() {
        Ok(overall) => overall,
        Err(e) => exit_now(Err(e)),
    };

    // #4948: every opt-in local action the report can be followed by lives in
    // `doctor_repair`, so this file stays the report and the actions stay
    // together.
    // #10212: a `--rotate-deps` FAIL row makes the command exit non-zero.
    let result = super::doctor_repair::run_post_report_actions(flags);
    // #12475: a plain report exits non-zero on any FAIL row.
    let action_selected = super::doctor_repair::has_post_report_action(flags);
    // #12475: a verdict the exit code does not carry gets one stderr note.
    if let Some(note) = exit_note(overall, action_selected) {
        eprintln!("{note}");
    }
    let result = report_exit(overall, action_selected, result);
    // #11885: a timed-out phase still holds a blocking-pool thread, and the
    // runtime's drop waits for every one; exit now rather than wait on it.
    exit_now(result)
}

/// The report's rows: printed as they arrive, or held for one JSON document.
///
/// Why (#10973): the text report prints each row as soon as it is known, so a
/// slow run is visibly running; `--json` must print nothing but the document.
/// What: [`Self::push`] prints a row unless `json`; [`Self::finish`] prints the
/// verdict line and the once-per-release notice, or the [`DoctorReport`], and
/// returns the worst status.
/// Test: `tm_doctor_shows_savings_per_tool_and_per_subagent_in_both_forms`.
struct ReportRows {
    json: bool,
    checks: Vec<DoctorCheck>,
}

impl ReportRows {
    fn new(json: bool) -> Self {
        Self {
            json,
            checks: Vec::new(),
        }
    }

    fn push(&mut self, check: DoctorCheck) {
        if !self.json {
            print_check(&check);
        }
        self.checks.push(check);
    }

    fn extend(&mut self, checks: impl IntoIterator<Item = DoctorCheck>) {
        for check in checks {
            self.push(check);
        }
    }

    fn finish(self) -> anyhow::Result<CheckStatus> {
        let report = DoctorReport::from_checks(self.checks);
        if self.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
            return Ok(report.overall);
        }
        println!(
            "\noverall: {} {}",
            status_icon(report.overall),
            match report.overall {
                CheckStatus::Ok => "all checks passed",
                CheckStatus::Warn => "passed with warnings",
                // Issue #4005: deliberately not phrased as a pass. A check that
                // could not be determined has not passed.
                CheckStatus::Unknown =>
                    "one or more checks could not be determined — health is UNKNOWN",
                CheckStatus::Fail => "one or more checks failed",
            },
        );
        // #11003: once per release; a store failure never fails doctor.
        super::whats_new::print_doctor_notice();
        Ok(report.overall)
    }
}

/// The exit result of one `tm doctor` run.
///
/// Why (#12475): doctor printed `overall: ❌ one or more checks failed` and
/// exited 0, so a script or install check read a failed report as a pass;
/// `docs/plans/tm-release-regression-gate.md` requires a non-zero exit on any
/// FAIL row.
/// What: with an opt-in action selected (`--fix`, `--fix-skills`,
/// `--rotate-deps`, ...), returns `actions` unchanged: the report above it
/// lists the rows the action repairs, so the action's own result is the
/// outcome. Otherwise `Err` when `overall` is `Fail`, and `Ok` for `Ok`, `Warn`
/// and `Unknown`, which keep exiting 0.
/// Test: `a_plain_report_exits_non_zero_only_on_a_fail_verdict`,
/// `an_action_run_exits_on_the_actions_result_alone`,
/// `tm_doctor_exits_non_zero_when_a_check_fails`.
fn report_exit(
    overall: CheckStatus,
    action_selected: bool,
    actions: anyhow::Result<()>,
) -> anyhow::Result<()> {
    if action_selected {
        return actions;
    }
    actions?;
    match overall {
        CheckStatus::Fail => Err(anyhow::anyhow!(
            "one or more doctor checks failed (the \u{274c} rows above)"
        )),
        CheckStatus::Ok | CheckStatus::Warn | CheckStatus::Unknown => Ok(()),
    }
}

/// The one stderr note for a verdict the exit code does not carry, if any.
///
/// Why (#12475, Architect ruling): two runs exit without signalling a non-pass
/// verdict — an action run, whose exit is the action's result, after a FAIL
/// report; and a plain report whose verdict is UNKNOWN, which exits 0. A script
/// reading only the exit code would miss both.
/// What: the FAIL note for an action run with a `Fail` verdict; the UNKNOWN
/// note for a plain report with an `Unknown` verdict; `None` otherwise. An
/// action run with an `Unknown` verdict gets no note, because its exit code
/// is the action's, not 0.
/// Test: `a_fail_verdict_under_an_action_gets_one_note`,
/// `an_unknown_verdict_on_a_plain_report_gets_one_note`.
fn exit_note(overall: CheckStatus, action_selected: bool) -> Option<&'static str> {
    match (overall, action_selected) {
        (CheckStatus::Fail, true) => Some(FAIL_UNDER_ACTION_NOTE),
        (CheckStatus::Unknown, false) => Some(UNKNOWN_VERDICT_NOTE),
        _ => None,
    }
}

/// Stderr note: an action run's exit code hides a FAIL report (#12475).
const FAIL_UNDER_ACTION_NOTE: &str =
    "note: report verdict was FAIL; exit code is the action's result";

/// Stderr note: an UNKNOWN report exits 0 (#12475).
const UNKNOWN_VERDICT_NOTE: &str = "note: doctor health is UNKNOWN (\u{2754} rows above); exit 0";

/// How long the machine-wide settings walk behind `hook-interpreter` may run (#11885).
///
/// #12403: the row budget, not 20 s; the walk now starts with the battery.
/// Test: `the_settings_walk_bound_is_the_row_budget`.
const SETTINGS_WALK_TIMEOUT: Duration = trusty_mpm::core::doctor_bounded::ROW_BUDGET;

/// The share of `limit` the walk itself may spend; the rest scans the files.
/// #12500: the walk stops entering directories here, inside the row deadline.
const WALK_SHARE_NUM: u32 = 3;
const WALK_SHARE_DEN: u32 = 4;

/// The `hook-interpreter` and `notify-supervisor-asset` rows, bounded.
///
/// Why (#11885): the walk covers the whole home directory to depth 8 and took
/// 78 s on a full home, with nothing printed meanwhile. #12500: on a host
/// with ~600 worktrees it still missed the 8 s row deadline.
/// What: runs [`super::doctor_settings_walk::doctor_settings_files`] on the
/// blocking pool. It enters no linked worktree and stops entering directories
/// at three quarters of `limit`, so it answers in time with a partial list
/// the row names as partial (`Warn`). Past `limit` (a backstop), one
/// `Unknown` timeout row; a panicked walk is one `Unknown` row naming the
/// panic.
/// Test: `a_settings_walk_past_its_limit_is_one_timeout_row`,
/// `a_partial_walk_is_a_definite_row_that_names_what_it_left_out_12500`.
async fn hook_interpreter_rows_within(
    project_dir: Option<PathBuf>,
    limit: Duration,
) -> Vec<DoctorCheck> {
    let deadline = std::time::Instant::now() + limit * WALK_SHARE_NUM / WALK_SHARE_DEN;
    let walk = tokio::task::spawn_blocking(move || {
        super::doctor_settings_walk::doctor_settings_files(
            project_dir.as_deref(),
            dirs::home_dir().as_deref(),
            deadline,
        )
    });
    rows_from_walk(walk, limit).await
}

/// Grade a settings walk against `limit`; split out so a test can hand in a
/// walk that never finishes.
async fn rows_from_walk(
    walk: tokio::task::JoinHandle<super::doctor_settings_walk::SettingsWalk>,
    limit: Duration,
) -> Vec<DoctorCheck> {
    match trusty_mpm::core::doctor_bounded::within(HOOK_INTERPRETER, limit, walk).await {
        Ok(Ok(walk)) => {
            let mut rows =
                trusty_mpm::core::hook_interpreter_doctor::hook_interpreter_rows(&walk.files);
            // #12500: a partial walk is stated, and is never a clean `Ok`.
            if let (Some(note), Some(row)) = (walk.not_scanned(), rows.first_mut()) {
                if walk.cut_short {
                    row.status = row.status.worst(CheckStatus::Warn);
                }
                row.message = format!("{}; {note}", row.message);
            }
            rows
        }
        Ok(Err(e)) => vec![DoctorCheck::new(
            HOOK_INTERPRETER,
            CheckStatus::Unknown,
            format!("the settings walk did not complete: {e}"),
        )],
        Err(row) => vec![row],
    }
}

/// The row name `hook_interpreter_rows` reports first.
const HOOK_INTERPRETER: &str = "hook-interpreter";

/// Exit with `result`'s code without waiting on the blocking pool (#11885).
///
/// What: flushes stdout, then exits 0 on `Ok`; on `Err` prints the error as a
/// returned `main` error would and exits 1.
fn exit_now(result: anyhow::Result<()>) -> ! {
    use std::io::Write as _;
    let code = match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Error: {e:?}");
            1
        }
    };
    let _ = std::io::stdout().flush();
    std::process::exit(code)
}

/// Run the daemon's own check battery in this process.
///
/// Why (#6336): the battery reads the filesystem, `gh`, launchd, and this
/// binary — none of it needs a server. Routing it through
/// [`run_doctor_for_manager`] rather than re-deriving the fleet inputs here is
/// what guarantees `tm doctor` and `GET /api/v1/doctor` report the same checks.
/// What: opens the managed-session store read-only over a real tmux driver
/// (falling back to a no-op driver when tmux is absent, as `tm supervisor`
/// does) and delegates. `SessionStore::load` returns an empty store when the
/// file is absent, so a machine that has never run a managed session needs no
/// daemon, no store, and no tmux.
/// Test: `tm_doctor_reports_every_local_check_with_no_daemon`.
async fn local_report(project_dir: Option<&Path>) -> anyhow::Result<DoctorReport> {
    let data_dir = FrameworkPaths::default().root.join("session-manager");
    let tmux: Arc<dyn ManagedTmuxDriver> = match RealTmuxDriver::discover() {
        Ok(driver) => Arc::new(driver),
        // Not an error for a diagnostic: without tmux the worktree probe simply
        // observes no live panes, which its own classification already reports
        // as UNKNOWN rather than as a reclaimable orphan.
        Err(_) => Arc::new(NoopTmuxDriver),
    };
    let mgr = SessionManager::new(&data_dir, tmux).await?;
    Ok(run_doctor_for_manager(&mgr, project_dir).await)
}

/// The project directory the report is scoped to.
///
/// Why (#7757): `--dir` must never degrade to the cwd; a typo would otherwise
/// report on the wrong project and read as a clean bill of health.
/// What: `None` keeps the historical cwd scope. `Some(path)` is canonicalized
/// and must be a directory, else an error naming the path.
/// Test: `resolve_project_dir_*` below; `tm_doctor_dir_*` in
/// `tests/tm_doctor_standalone.rs`.
fn resolve_project_dir(dir: Option<&Path>) -> anyhow::Result<Option<PathBuf>> {
    let Some(dir) = dir else {
        return Ok(std::env::current_dir().ok());
    };
    let resolved = dir
        .canonicalize()
        .map_err(|e| anyhow::anyhow!("--dir {}: cannot resolve: {e}", dir.display()))?;
    if !resolved.is_dir() {
        anyhow::bail!("--dir {}: not a directory", dir.display());
    }
    Ok(Some(resolved))
}

/// The report line naming the project the check battery was scoped to.
///
/// Why (#10565): project-scoped rows such as `deployment` FAIL in a directory
/// with no project settings, and a report that never named the directory read
/// as a broken install — or, for `--fix`, hid which project it would repair.
/// What: `project: <path> (--dir)` or `project: <path> (cwd)`, by where the
/// path came from; `project: none (cwd unreadable)` with no path.
/// Test: `project_header_names_a_dir_flag_target`,
/// `project_header_names_the_cwd`, `project_header_says_none_without_a_path`.
fn project_header(project_dir: Option<&Path>, from_dir_flag: bool) -> String {
    match project_dir {
        Some(dir) if from_dir_flag => format!("project: {} (--dir)", dir.display()),
        Some(dir) => format!("project: {} (cwd)", dir.display()),
        None => "project: none (cwd unreadable)".to_string(),
    }
}

/// The rows that depend on a daemon answering, in the order they print.
///
/// Why: exactly one row reports whether the daemon is there (#6336). The other
/// two — #2332 staleness and #4230 orphan detection — are comparisons ABOUT a
/// daemon's answer, so with no answer there is nothing to compare and they are
/// SKIPPED rather than reported as a warning or an unknown. Reporting them
/// anyway is what used to drag a perfectly healthy daemonless run to an overall
/// verdict of UNKNOWN, restating the daemon row twice in worse words.
/// What: one bounded `/health` probe, shared by all three rows so they can
/// never straddle a restart and describe two different daemons (#4230 review).
/// Test: `tm_doctor_reports_every_local_check_with_no_daemon` covers the
/// skip; the two comparisons keep their own unit tests.
async fn daemon_rows(daemon: &trusty_mpm::client::DaemonClient) -> Vec<DoctorCheck> {
    let (reachability, snapshot) = doctor_daemon_row::probe_daemon(daemon).await;
    // #6288: the row names the transport the probe used.
    let mut rows = vec![doctor_daemon_row::daemon_check(
        reachability,
        &daemon.transport_label(),
    )];
    if let Some(snapshot) = snapshot.as_ref() {
        debug_assert_eq!(reachability, DaemonReachability::Reachable);
        // #4230: the restart hint is resolved from this host's launchd state,
        // because `tm restart` is a hard error where launchd owns the daemon.
        // #12412: except in an isolated environment, which skips the lookup.
        rows.push(super::doctor_stale::stale_daemon_row(snapshot));
        rows.push(super::doctor_orphan::orphan_daemon_check(Some(snapshot)));
    }
    // #9007: the records live in the daemon's memory; no answer is a Warn, never Ok.
    rows.push(super::doctor_unbound_delegations::unbound_delegations_row(
        snapshot.as_ref(),
    ));
    // #8261: build leases are local flocks, so this row needs no daemon answer.
    rows.push(super::doctor_builder_cap::builder_cap_row());
    // #8451: the slot pool's volume against the daemon's eviction threshold.
    rows.push(super::doctor_slot_pool::slot_pool_budget_row());
    // #10212: debug/deps entry counts, bounded so the check never stalls the host.
    // #12403: off the runtime thread, so the battery joined beside it runs on.
    rows.push(
        trusty_mpm::core::doctor_bounded::blocking_row(
            "deps_budget",
            super::doctor_deps_budget::deps_budget_row,
        )
        .await,
    );
    // #8454 S2c: read-only channel route policy rows, each load bounded.
    rows.extend(super::doctor_channels::channel_rows().await);
    // #12715: one row per live session's MCP server older than its binary.
    let drift = tokio::task::spawn_blocking(super::mcp_drift_hook::doctor_rows).await;
    rows.extend(drift.unwrap_or_default());
    rows
}

/// Print one check as an icon, a padded name, and its message.
fn print_check(check: &DoctorCheck) {
    println!(
        "  {} {:<21} {}",
        status_icon(check.status),
        check.name,
        check.message,
    );
}

/// Map a check status to its one-glance icon.
fn status_icon(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Ok => "\u{2705}",
        CheckStatus::Warn => "\u{26a0}\u{fe0f}",
        // Never ✅ (issue #4005): an indeterminate check must not read as
        // healthy at a glance.
        CheckStatus::Unknown => "\u{2754}",
        CheckStatus::Fail => "\u{274c}",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #10973: `--json` prints one document, so it refuses the actions that
    /// print their own output after the report. Nothing turns it on by itself.
    #[test]
    fn cli_parses_doctor_json() {
        use clap::Parser as _;
        let parse = |args: &[&str]| crate::cli::Cli::try_parse_from(args);
        assert!(parse(&["tm", "doctor", "--json"]).is_ok());
        assert!(parse(&["tm", "doctor", "--json", "--fix"]).is_err());
    }

    #[test]
    fn resolve_project_dir_canonicalizes_an_existing_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let got = resolve_project_dir(Some(tmp.path())).unwrap().unwrap();
        assert_eq!(got, tmp.path().canonicalize().unwrap());
    }

    #[test]
    fn resolve_project_dir_rejects_a_missing_path() {
        let tmp = tempfile::tempdir().unwrap();
        let err = resolve_project_dir(Some(&tmp.path().join("nope"))).unwrap_err();
        assert!(err.to_string().contains("cannot resolve"), "{err}");
    }

    #[test]
    fn resolve_project_dir_rejects_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f");
        std::fs::write(&file, "x").unwrap();
        let err = resolve_project_dir(Some(&file)).unwrap_err();
        assert!(err.to_string().contains("not a directory"), "{err}");
    }

    // #10565: one test per `project_header` arm.
    #[test]
    fn project_header_names_a_dir_flag_target() {
        let got = project_header(Some(Path::new("/srv/acme")), true);
        assert_eq!(got, "project: /srv/acme (--dir)");
    }

    #[test]
    fn project_header_names_the_cwd() {
        let got = project_header(Some(Path::new("/srv/acme")), false);
        assert_eq!(got, "project: /srv/acme (cwd)");
    }

    #[test]
    fn project_header_says_none_without_a_path() {
        assert_eq!(
            project_header(None, false),
            "project: none (cwd unreadable)"
        );
    }

    /// #12475: only a FAIL verdict fails a plain report; WARN and UNKNOWN exit 0.
    #[test]
    fn a_plain_report_exits_non_zero_only_on_a_fail_verdict() {
        let err = report_exit(CheckStatus::Fail, false, Ok(())).unwrap_err();
        assert!(err.to_string().contains("checks failed"), "{err}");
        for status in [CheckStatus::Ok, CheckStatus::Warn, CheckStatus::Unknown] {
            assert!(report_exit(status, false, Ok(())).is_ok(), "{status:?}");
        }
    }

    /// #12475: `--fix` and the other actions keep their own exit: a FAIL
    /// report with a clean action exits 0, and an action error still fails.
    #[test]
    fn an_action_run_exits_on_the_actions_result_alone() {
        assert!(report_exit(CheckStatus::Fail, true, Ok(())).is_ok());
        let failed = report_exit(CheckStatus::Ok, true, Err(anyhow::anyhow!("rotate FAIL")));
        assert!(failed.is_err());
    }

    /// #12475: an action run after a FAIL report prints the FAIL note, once.
    #[test]
    fn a_fail_verdict_under_an_action_gets_one_note() {
        let note = exit_note(CheckStatus::Fail, true).expect("a FAIL note");
        assert_eq!(
            note,
            "note: report verdict was FAIL; exit code is the action's result"
        );
        assert_eq!(note.lines().count(), 1);
        // A plain FAIL report already exits 1 with its error line: no note.
        assert_eq!(exit_note(CheckStatus::Fail, false), None);
        for status in [CheckStatus::Ok, CheckStatus::Warn, CheckStatus::Unknown] {
            assert_eq!(exit_note(status, true), None, "{status:?}");
        }
    }

    /// #12475: a plain UNKNOWN report exits 0 and prints the UNKNOWN note, once.
    #[test]
    fn an_unknown_verdict_on_a_plain_report_gets_one_note() {
        let note = exit_note(CheckStatus::Unknown, false).expect("an UNKNOWN note");
        assert_eq!(
            note,
            "note: doctor health is UNKNOWN (\u{2754} rows above); exit 0"
        );
        assert_eq!(note.lines().count(), 1);
        assert!(report_exit(CheckStatus::Unknown, false, Ok(())).is_ok());
        for status in [CheckStatus::Ok, CheckStatus::Warn] {
            assert_eq!(exit_note(status, false), None, "{status:?}");
        }
    }

    /// #12403: the walk's own bound may not exceed one row's budget; 20 s was
    /// over the whole 15 s doctor budget.
    #[test]
    fn the_settings_walk_bound_is_the_row_budget() {
        assert!(
            SETTINGS_WALK_TIMEOUT <= trusty_mpm::core::doctor_bounded::ROW_BUDGET,
            "{SETTINGS_WALK_TIMEOUT:?}"
        );
    }

    /// #11885: a walk that does not finish costs one `Unknown` timeout row,
    /// and the call returns at its limit instead of waiting on the walk.
    #[tokio::test]
    async fn a_settings_walk_past_its_limit_is_one_timeout_row() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let walk = tokio::task::spawn_blocking(move || {
            // Held until the test releases it, so the walk cannot finish first.
            let _ = held.recv();
            super::super::doctor_settings_walk::SettingsWalk::default()
        });
        let rows = tokio::time::timeout(
            Duration::from_secs(10),
            rows_from_walk(walk, Duration::from_millis(50)),
        )
        .await
        .expect("the settings walk is unbounded: the rows waited on it");
        release.send(()).expect("release the held walk");

        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].name, HOOK_INTERPRETER);
        assert_eq!(rows[0].status, CheckStatus::Unknown);
        assert!(rows[0].message.contains("timed out"), "{}", rows[0].message);
    }

    /// 🔴 #12500: a walk cut short by its own bound is a definite `Warn` row
    /// that names what it left out — not the `Unknown` timeout row.
    ///
    /// Fails on `origin/main`: the walk had no bound of its own, so a large
    /// home always ended in the timeout row.
    #[tokio::test]
    async fn a_partial_walk_is_a_definite_row_that_names_what_it_left_out_12500() {
        let walk =
            tokio::task::spawn_blocking(|| super::super::doctor_settings_walk::SettingsWalk {
                files: Vec::new(),
                worktrees_skipped: 3,
                cut_short: true,
            });
        let rows = rows_from_walk(walk, Duration::from_secs(5)).await;
        assert_eq!(rows[0].name, HOOK_INTERPRETER);
        assert_eq!(rows[0].status, CheckStatus::Warn, "{}", rows[0].message);
        assert!(
            rows[0].message.contains("3 linked worktree(s)"),
            "{}",
            rows[0].message
        );
        assert!(
            rows[0].message.contains("time bound"),
            "{}",
            rows[0].message
        );
    }
}
