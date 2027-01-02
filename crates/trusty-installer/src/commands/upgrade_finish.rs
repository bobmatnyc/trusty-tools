//! The tail of one member's `tctl upgrade`: sign, then restart the daemon or
//! shadow-check the binary (#4964, #6290, #11587).
//!
//! Why: moved out of `upgrade.rs` unchanged to keep it under the SLOC cap;
//! activating a verified upgrade is one concern once the binary is placed.
//! What: [`finish_member`] and its [`upgrade_summary`]; [`restart_daemon_member`]
//! acts on the [`RestartPlan`] that [`restart_plan`] decides, and
//! [`evict_result`] maps a retired-unit eviction.
//! Test: `upgrade_tests.rs` (`upgrade_summary_*`, `restart_plan_*`,
//! `evict_result_*`).

use super::{shadow_check, Signer, UpdateCandidate, UpgradeDetail};
use crate::commands::{browser_service, lifecycle, service_bootstrap, stable_set};

/// #14979: an upgrade never registers a service nobody asked for.
const UPGRADE: browser_service::Caller = browser_service::Caller::Upgrade;

/// Activate (daemon) or shadow-check (non-daemon) a verified upgrade.
///
/// Why: both install branches of [`upgrade_one`] end the same way once the
/// placed binary has proved its version; one tail keeps them from drifting.
/// What: #11587: every binary the member places is signed first, through
/// `signer`; a failed sign is `Err` and restarts nothing. Then a daemon is
/// restarted via [`restart_daemon_member`] (#4964 — the
/// restart is new on the cargo branch too; it used to be a manual hint
/// reported as success); a non-daemon runs `shadow_check::detect_all` (#3554).
/// The detail names installed → applied and, when they differ, crates.io's
/// latest (#8642). #13675: trusty-browser signs through the attested gate and
/// restarts its broker there (`browser_service::restart_broker`); the step's
/// result folds into the detail and never fails the upgrade itself.
/// Test: `tests::upgrade_summary_names_installed_applied_and_latest`; the
/// restart and shadow probes are side-effecting.
pub(super) async fn finish_member(
    c: &UpdateCandidate,
    applied: String,
    bin_path: std::path::PathBuf,
    path_env: &std::ffi::OsStr,
    signer: &mut Signer,
) -> anyhow::Result<UpgradeDetail> {
    let summary = upgrade_summary(c, &applied);
    // #11587: sign the placed binaries first; a failed sign restarts nothing.
    let binaries = trusty_common::bin_resolve::installed_binaries(&c.crate_name);
    let not_signed = |why: String| anyhow::anyhow!("{why}; {} was not restarted", c.binary);
    if c.daemon {
        let restarted = signer
            .sign_then_start(&bin_path, &binaries, || restart_daemon_member(c))
            .map_err(not_signed)??;
        let detail = format!("{summary}; {restarted}");
        return Ok(UpgradeDetail::ok(detail, applied, bin_path));
    }
    let service = if c.crate_name == browser_service::MEMBER {
        // #13675: "Restart on change" — the broker runs the new binary.
        let placed_new = c.installed.as_deref() != Some(applied.as_str());
        signer
            .sign_then_start_attested(&bin_path, &binaries, |signing| {
                browser_service::restart_broker(&bin_path, placed_new, signing, UPGRADE)
            })
            .map_err(not_signed)?
    } else {
        signer
            .sign_member(&bin_path, &binaries)
            .map_err(anyhow::Error::msg)?;
        browser_service::Step::quiet()
    };
    let shadows = shadow_check::detect_all(&binaries, &bin_path, Some(&applied), path_env).await;
    let ok = UpgradeDetail::ok(summary, applied, bin_path).with_service(service);
    Ok(UpgradeDetail::from_shadows(ok, shadows))
}

/// The human summary of a verified upgrade (#8642).
///
/// Why: a prebuilt can advance the install yet lag crates.io (#6164); the
/// operator must see both numbers rather than a bare "upgraded".
/// What: `upgraded <installed> → <applied>`, plus `(crates.io latest <v>)`
/// when the applied version is not the latest.
/// Test: `tests::upgrade_summary_names_installed_applied_and_latest`.
pub(super) fn upgrade_summary(c: &UpdateCandidate, applied: &str) -> String {
    let installed = c.installed.as_deref().unwrap_or("(absent)");
    let mut s = format!("upgraded {installed} → {applied}");
    if applied != c.latest {
        s.push_str(&format!(" (crates.io latest {})", c.latest));
    }
    s
}

/// Activate a just-placed daemon binary by restarting the member (#4964).
///
/// Why: placing a binary on disk does nothing to a running daemon — launchd
/// keeps the old process, and its plist keeps pointing wherever it pointed
/// before. Until this landed, `tctl upgrade` produced exactly that state and
/// reported success. Routing through [`lifecycle::restart_member`] means
/// upgrade and `tctl restart` share ONE restart implementation, so the
/// port-guard-then-`bootout`-then-`bootstrap` ordering (#4470) and the
/// `ExitTimeOut` drain window apply here for free. `launchctl kickstart -k` is
/// deliberately not used: it sends `SIGKILL` and drops in-flight requests.
///
/// What: dispatches on [`stable_set::manage_strategy_for`] — the same
/// rule `tctl start|stop|restart` uses — so a launchd member is booted out and
/// back in, and trusty-mpm (process-managed) goes through its own `restart`
/// subcommand. On a non-macOS host a launchd member has no supervisor to
/// restart, so the binary-upgrade is reported with a manual-restart note rather
/// than a spurious failure.
///
/// Test: `tests::restart_plan_*` pin the dispatch exhaustively; the
/// `launchctl`/subprocess calls themselves are side-effecting and are never
/// invoked from a unit test (doing so would bounce the host's live daemons).
fn restart_daemon_member(c: &UpdateCandidate) -> anyhow::Result<String> {
    match restart_plan(&c.binary, c.daemon, cfg!(target_os = "macos")) {
        RestartPlan::NoRestart(note) => Ok(note),
        RestartPlan::Restart(strategy) => lifecycle::restart_member(&c.binary, strategy),
        // #6290: not a restart — a member whose service is retired has its unit
        // CLEARED here, through the same `evict_retired_unit` the install pass
        // uses. Without this, `tctl upgrade` placed the new binary and left
        // `com.trusty.review` loaded, respawning a subcommand the new binary
        // answers with the retired-argv line, forever.
        RestartPlan::EvictRetired => evict_result(
            service_bootstrap::evict_retired_member(&c.binary),
            &c.binary,
        ),
    }
}

/// Turn a retired-unit eviction into an upgrade result (#6290).
///
/// Why: a unit that will not go down must FAIL the member's upgrade, not be
/// reported as a note — the whole point of the eviction is that nothing else on
/// the upgrade path will notice a unit still respawning.
/// What: maps a failing [`BootstrapAction`] to `Err`, anything else to its note.
/// Test: `tests::evict_result_failure_fails_the_upgrade`,
/// `tests::evict_result_success_is_a_note`.
pub(super) fn evict_result(
    action: service_bootstrap::BootstrapAction,
    binary: &str,
) -> anyhow::Result<String> {
    if action.is_failure() {
        anyhow::bail!("{}", action.note(binary));
    }
    Ok(action.note(binary))
}

/// What restarting a just-upgraded member requires, decided without doing it.
///
/// Why: the side effect here bounces a live daemon, so the DECISION has to be
/// separable from the act or it cannot be tested at all — and "does an upgraded
/// daemon get restarted?" is the whole of #4964's Phase 1a. Pinning it as data
/// means a future edit that quietly drops the restart for some member class
/// fails a test instead of silently reproducing the defect.
/// What: [`RestartPlan::Restart`] carries the lifecycle strategy to apply;
/// [`RestartPlan::NoRestart`] carries the reason nothing is bounced.
/// Test: `tests::restart_plan_*`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RestartPlan {
    /// Bounce the member using this strategy.
    Restart(stable_set::ManageStrategy),
    /// Nothing to bounce; the payload is the human note for the report.
    NoRestart(String),
    /// #6290: the member's launchd service is RETIRED — evict its unit instead
    /// of restarting anything. There is no replacement to bring up.
    EvictRetired,
}

/// Decide how a just-upgraded member should be restarted.
///
/// Why: see [`RestartPlan`]. `macos` is a parameter rather than a `cfg!` read
/// so both platform answers are testable from either host.
/// What: a non-daemon needs no restart. trusty-mpm is process-managed
/// ([`ManageStrategy::OwnVerb`]) and restarts on any platform. Every other
/// daemon is launchd-managed, which exists only on macOS — elsewhere the binary
/// is upgraded and the operator is told to restart it, rather than the upgrade
/// being reported as failed for a supervisor the host does not have.
/// Test: `tests::restart_plan_daemons_restart`,
/// `tests::restart_plan_non_daemon_is_a_noop`,
/// `tests::restart_plan_launchd_member_off_macos_is_manual`,
/// `tests::upgrade_evicts_a_retired_members_unit`.
pub(super) fn restart_plan(binary: &str, daemon: bool, macos: bool) -> RestartPlan {
    use crate::commands::stable_set::{manage_strategy_for, ManageStrategy};

    // #6290: checked BEFORE the strategy, because `manage_strategy_for` gives a
    // retired member `ManageStrategy::None` — correctly, it has no lifecycle —
    // which fell into the "not a daemon" no-op below and left the stale unit
    // loaded after every `tctl upgrade`. Keyed off RETIRED_SERVICES, so a member
    // retired later inherits this with no edit here.
    if service_bootstrap::member_has_retired_service(binary) {
        return RestartPlan::EvictRetired;
    }

    match manage_strategy_for(binary, daemon) {
        ManageStrategy::None => {
            RestartPlan::NoRestart("no restart needed (not a daemon)".to_owned())
        }
        // #11086: the same text `tctl restart` now prints off macOS.
        ManageStrategy::Launchd if !macos => {
            RestartPlan::NoRestart(lifecycle::manual_lifecycle_note("restart", binary))
        }
        strategy => RestartPlan::Restart(strategy),
    }
}
