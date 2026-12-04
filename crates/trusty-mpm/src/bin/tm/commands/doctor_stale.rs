//! Client-side stale-daemon version check for `tm doctor` (issue #2332).
//!
//! Why: split out of `commands::misc` to keep that file under the 500-SLOC
//! production cap (`misc.rs` was already near the ceiling before this
//! addition). This check must live in the `tm` CLI binary — not the daemon's
//! server-side `run_doctor` — because it needs THIS process's own
//! `CARGO_PKG_VERSION`: `tm doctor` always executes as the just-installed
//! binary, so its compiled-in version is the "installed" side of the
//! comparison; the daemon can only ever report on itself.
//! What: [`stale_daemon_check`] folds the caller's `/health` snapshot into a
//! [`trusty_mpm::core::doctor::DoctorCheck`] via
//! [`trusty_mpm::core::version_staleness::check_daemon_version_staleness`]. It
//! takes a snapshot, never an `Option`: #6336 made `tm doctor` standalone, so
//! the only caller reaches this line exactly when a daemon answered.
//! Test: the pure comparison logic is covered by
//! `core::version_staleness`'s own unit tests; the network fetch itself is
//! exercised indirectly by the executor's live-daemon doctor test.

use trusty_mpm::client::HealthSnapshot;
use trusty_mpm::core::build_identity::build_id;
use trusty_mpm::core::doctor::DoctorCheck;
use trusty_mpm::core::version_staleness::{BuildIdentity, check_daemon_version_staleness};

use super::launchd_probe::{DaemonLabelProbe, daemon_launchd_label, daemon_restart_command_for};

/// `tm doctor`'s stale-daemon row, with the live isolation flag and label probe.
///
/// Why (#12412): the restart hint comes from the host's launchd, so it must
/// know whether this client talks to an isolated daemon.
/// What: [`stale_row_with`] over [`trusty_mpm::core::isolated_environment`] and
/// [`daemon_launchd_label`].
/// Test: `isolated_stale_row_never_names_host_launchd_12412`.
pub(crate) fn stale_daemon_row(snapshot: &HealthSnapshot) -> DoctorCheck {
    stale_row_with(
        snapshot,
        trusty_mpm::core::isolated_environment(),
        daemon_launchd_label,
    )
}

/// [`stale_daemon_check`] with its restart hint resolved from injected inputs.
///
/// Why (#12412): under `TRUSTY_SANDBOX` / `TRUSTY_DATA_DIR_OVERRIDE` the daemon
/// answering `/health` is the isolated one, but the launchd label is the
/// host's, so a version skew printed a `launchctl bootout` of the PRODUCTION
/// daemon. `tm stop` makes the same call (#12226).
/// What: isolated, the label probe is not called and the hint is the generic
/// `tm restart`; otherwise the hint is exactly `daemon_restart_command()`.
/// Test: `isolated_stale_row_never_names_host_launchd_12412`,
/// `host_stale_row_keeps_the_launchd_restart_12412`.
pub(crate) fn stale_row_with(
    snapshot: &HealthSnapshot,
    isolated: bool,
    label_probe: impl FnOnce() -> DaemonLabelProbe,
) -> DoctorCheck {
    // #12412: an isolated client never looks up the host's launchd label.
    let probe = if isolated {
        DaemonLabelProbe::NotRegistered
    } else {
        label_probe()
    };
    stale_daemon_check(snapshot, &daemon_restart_command_for(probe.label()))
}

/// Fold the daemon's `/health` version into the #2332 stale-daemon
/// [`DoctorCheck`].
///
/// Why: separates the network fetch (untestable without a live daemon) from
/// the pure comparison in [`trusty_mpm::core::version_staleness`]. The snapshot
/// is passed IN rather than fetched here (#4230 review) so `tm doctor` samples
/// `/health` exactly once and every client-side check reasons about the same
/// daemon rather than several probes that could straddle a restart.
/// What: compares the snapshot's `version` against this process's own
/// `env!("CARGO_PKG_VERSION")` and resolves the remediation verb via
/// `restart_hint` — which is `launchctl bootout …` on a host where launchd
/// owns the daemon, because #4230 makes `tm restart` refuse there. There is no
/// unreachable-daemon branch: #6336 made the caller skip this check when no
/// daemon answered, so the parameter is a snapshot rather than an `Option`.
/// Test: the comparison logic is covered by `core::version_staleness`'s unit
/// tests; `tm_doctor_reports_the_absent_daemon_as_exactly_one_row` covers the
/// skip.
pub(crate) fn stale_daemon_check(snapshot: &HealthSnapshot, restart_hint: &str) -> DoctorCheck {
    // #7822: the version pair alone cleared a daemon serving pre-merge code
    // under the same semver, so the build ids decide once they agree.
    // #7873: that id is the compile-time one this `tm` bin was built with, not
    // a stat of its file on disk — the daemon runs the sibling `trusty-mpm`
    // bin, a different file from the same build, so a file fingerprint could
    // never match and the Warn never cleared.
    check_daemon_version_staleness(
        env!("CARGO_PKG_VERSION"),
        &snapshot.version,
        BuildIdentity {
            installed: Some(build_id()),
            daemon: &snapshot.build_id,
        },
        restart_hint,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use trusty_mpm::core::doctor::CheckStatus;

    /// The production daemon's launchd label, as the host would resolve it.
    const LABEL: &str = "com.trusty.mpm";

    /// A daemon reporting v0.0.1, older than any installed `tm`: a version skew.
    fn skewed_snapshot() -> HealthSnapshot {
        serde_json::from_str(r#"{"status":"ok","pid":222,"version":"0.0.1"}"#)
            .expect("a /health payload parses")
    }

    /// #12412: an isolated client with a version skew gets the generic restart
    /// and never looks up, or names, the host's launchd unit.
    #[test]
    fn isolated_stale_row_never_names_host_launchd_12412() {
        let probed = std::cell::Cell::new(false);
        let check = stale_row_with(&skewed_snapshot(), true, || {
            probed.set(true);
            DaemonLabelProbe::Registered(LABEL.to_string())
        });
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        for forbidden in ["launchctl", "bootout", LABEL] {
            assert!(
                !check.message.contains(forbidden),
                "message names `{forbidden}`: {}",
                check.message
            );
        }
        assert!(check.message.contains("`tm restart`"), "{}", check.message);
        assert!(
            !probed.get(),
            "an isolated client queried the host's launchd"
        );
    }

    /// #12412: outside isolation the row still probes launchd and prints the
    /// bootout-wait-bootstrap restart, so a guard stuck at `true` fails here.
    #[test]
    fn host_stale_row_keeps_the_launchd_restart_12412() {
        let probed = std::cell::Cell::new(false);
        let check = stale_row_with(&skewed_snapshot(), false, || {
            probed.set(true);
            DaemonLabelProbe::Registered(LABEL.to_string())
        });
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        super::super::launchd_probe::assert_restart_order(&check.message, LABEL);
        assert!(probed.get(), "a host client skipped the launchd lookup");
    }
}
