//! Checks this host cannot run, and the reason they do not count (#12875).
//!
//! Why: on Linux `tctl install` exited 2 with nothing broken. Every daemon start
//! path is a launchd job, so the verify tail read the never-started daemons as
//! `down`; and trusty-analyze cannot start while trusty-search is down, so the
//! deployment audit read its failed start as an unprobeable daemon.
//! What: [`launchd_only`] names a refused member whose only start path is a
//! launchd job on a host without launchd; [`dependency_down`] names a probe that
//! is skipped because a member it needs to start is not serving. Both return the
//! reason the report prints, and nothing else in this module decides a verdict.
//! Test: `tests::launchd_only_needs_a_refusal_off_macos_12875`,
//! `tests::dependency_down_skips_analyze_only_while_search_is_not_serving_12875`.

use super::deployment_record::{classify_running, RunningVersion};
use super::probe::probe_member_health;
use super::probe_http::ProbeOutcome;
use super::stable_set::{manage_strategy_for, ManageStrategy};

/// What a launchd-only step reports on a host without launchd.
pub const NO_LAUNCHD: &str = "not applicable on Linux: launchd is macOS-only";

/// Members whose probe starts them, and the member each needs to start.
///
/// trusty-analyze is on-demand (ADR-0032): its probe starts it, and its startup
/// refuses to bind while trusty-search is not reachable.
const START_NEEDS: [(&str, &str); 1] = [("trusty-analyze", "trusty-search")];

/// Whether this host runs launchd.
pub fn host_has_launchd() -> bool {
    cfg!(target_os = "macos")
}

/// Why a member's refused probe does not count on this host, if it does not.
///
/// Why: off macOS no step of `tctl install` starts a `Launchd` member or the
/// trusty-mpm supervisor (an `OwnVerb` member started by a launchd job), so
/// nothing listening is the expected state, not a failure (#11083 owns a Linux
/// start path).
/// What: [`NO_LAUNCHD`] iff `launchd` is false, `manage` is `Launchd` or
/// `OwnVerb`, and `outcome` is [`ProbeOutcome::Refused`]. Any other outcome
/// (a timeout, an error answer, a failed probe) is a real result and gets `None`.
/// Test: `tests::launchd_only_needs_a_refusal_off_macos_12875`.
pub fn launchd_only(
    manage: ManageStrategy,
    outcome: &ProbeOutcome,
    launchd: bool,
) -> Option<&'static str> {
    let started_by_launchd = matches!(manage, ManageStrategy::Launchd | ManageStrategy::OwnVerb);
    let refused = matches!(outcome, ProbeOutcome::Refused);
    (!launchd && started_by_launchd && refused).then_some(NO_LAUNCHD)
}

/// Why `binary`'s probe is skipped, when a member it needs to start is down.
///
/// Why: the probe of an on-demand member starts it; with its dependency down
/// the start fails and the probe reports that as a failed daemon.
/// What: for a [`START_NEEDS`] member, asks `probe` about the dependency and
/// returns the reason when it is not serving (nothing listening, no address, or
/// not installed — [`RunningVersion::NotServing`]). `None`, without probing,
/// for any other member, and `None` when the dependency answers in any way, so a
/// failure while the dependency is up still counts.
/// Test: `tests::dependency_down_skips_analyze_only_while_search_is_not_serving_12875`.
pub fn dependency_down(binary: &str, probe: &dyn Fn(&str) -> ProbeOutcome) -> Option<String> {
    let (_, needs) = START_NEEDS.iter().find(|(member, _)| *member == binary)?;
    if classify_running(&probe(needs)) != RunningVersion::NotServing {
        return None;
    }
    Some(format!(
        "not checked: {needs} is not reachable, and {binary} cannot start without it; \
         start {needs} first"
    ))
}

/// The production dependency probe for [`dependency_down`].
pub fn probe_dependency(binary: &str) -> ProbeOutcome {
    probe_member_health(binary, manage_strategy_for(binary, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: AC1 of #12875, and its Fail-Open Check — only "nothing listening"
    /// on a host without launchd is excused.
    /// What: a refused `Launchd` or `OwnVerb` member off macOS is not
    /// applicable; the same refusal with launchd, a `None` member, and every
    /// other outcome off macOS are not.
    /// Test: This is the test.
    #[test]
    fn launchd_only_needs_a_refusal_off_macos_12875() {
        let refused = ProbeOutcome::Refused;
        for manage in [ManageStrategy::Launchd, ManageStrategy::OwnVerb] {
            assert_eq!(launchd_only(manage, &refused, false), Some(NO_LAUNCHD));
            assert_eq!(
                launchd_only(manage, &refused, true),
                None,
                "macOS unchanged"
            );
        }
        assert_eq!(launchd_only(ManageStrategy::None, &refused, false), None);
        for real in [
            ProbeOutcome::Timeout,
            ProbeOutcome::NoAddress,
            ProbeOutcome::HttpError { status: 500 },
            ProbeOutcome::ProbeFailed {
                detail: "boom".to_owned(),
            },
        ] {
            assert_eq!(
                launchd_only(ManageStrategy::Launchd, &real, false),
                None,
                "{real:?} is a real result"
            );
        }
        assert!(NO_LAUNCHD.contains("not applicable on Linux"));
    }

    /// Why: AC2 of #12875 and its error arm: the skip holds only while
    /// trusty-search is not serving.
    /// What: trusty-analyze is skipped, naming trusty-search, for each
    /// not-serving outcome; a serving or erroring trusty-search leaves the probe
    /// to run; another member never probes a dependency.
    /// Test: This is the test.
    #[test]
    fn dependency_down_skips_analyze_only_while_search_is_not_serving_12875() {
        for down in [
            ProbeOutcome::Refused,
            ProbeOutcome::NoAddress,
            ProbeOutcome::NotInstalled,
        ] {
            let asked = std::cell::RefCell::new(Vec::new());
            let probe = |b: &str| {
                asked.borrow_mut().push(b.to_owned());
                down.clone()
            };
            let why = dependency_down("trusty-analyze", &probe).expect("skipped");
            assert!(why.contains("trusty-search is not reachable"), "{why}");
            assert_eq!(asked.borrow().as_slice(), ["trusty-search"]);
        }
        let serving = |_: &str| ProbeOutcome::Serving {
            status: "ok".to_owned(),
            version: Some("1.0.0".to_owned()),
        };
        assert_eq!(dependency_down("trusty-analyze", &serving), None);
        let erroring = |_: &str| ProbeOutcome::HttpError { status: 500 };
        assert_eq!(dependency_down("trusty-analyze", &erroring), None);
        let never = |b: &str| -> ProbeOutcome { panic!("probed {b}") };
        assert_eq!(dependency_down("trusty-search", &never), None);
    }
}
