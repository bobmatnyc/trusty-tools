//! The trusty-browser broker row of `tctl stack doctor` (#13675).
//!
//! Why: trusty-browser is a stable-set member but not a daemon member. Its
//! broker serves Unix sockets only, so the HTTP probe every daemon row runs
//! would read `down`, and `trusty-browser install-service` owns its launchd
//! job, so `tctl` manages no lifecycle for it. The doctor still owes the
//! operator an answer to "is the broker serving?".
//!
//! What: [`diagnose_browser_broker`] gathers the facts (binary installed,
//! launchd plist present, platform) and [`classify`] turns them into a health
//! word, connecting to `~/.trusty/browser/operator.sock` only when a connect
//! can mean something. The row is a [`BrokerDoctor`], kept out of the daemon
//! `members` table that vmtest-harness reads as its daemon-liveness set.
//!
//! Test: `tests::installed_and_reachable_is_healthy`,
//! `tests::installed_and_unreachable_is_down`,
//! `tests::not_installed_never_probes`,
//! `tests::off_macos_and_unconfigured_never_probe`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use trusty_common::uds::{probe_socket_verdict, SocketVerdict};

use crate::commands::plist_label::plist_path_for;
use crate::commands::probe::{health_str, resolve_binary_path};
use crate::commands::runtime::block_on;
use crate::commands::stable_set::select_members;
use crate::commands::update_engine::installed_version;

/// The stable-set member whose broker this row reports.
pub const BROWSER_MEMBER: &str = "trusty-browser";

/// Health word: the binary is installed, but `install-service` never ran.
pub const NOT_CONFIGURED: &str = "not_configured";

/// Health word: this platform runs no broker service (it is launchd-only).
pub const NOT_APPLICABLE: &str = "n/a";

/// One connect to a local socket answers in microseconds; 2 s bounds a wedge.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The facts [`classify`] decides from, gathered before any connect.
#[derive(Clone, Copy, Debug)]
pub struct BrokerFacts {
    /// The `trusty-browser` binary resolves on PATH or in the cargo bin dir.
    pub installed: bool,
    /// The host is macOS, the one platform `install-service` supports.
    pub macos: bool,
    /// `~/Library/LaunchAgents/com.trusty.browser.plist` exists.
    pub service_installed: bool,
}

/// The broker row `tctl stack doctor` prints and serialises under `brokers`.
///
/// Why: a separate type keeps the row out of [`super::doctor::MemberDoctor`],
/// whose daemon checks (plist, recorded port, HTTP health) do not apply.
/// What: the member, its installed version, the socket probed, and the health
/// word from [`classify`].
/// Test: `super::doctor::tests::broker_rows_fold_into_the_verdict`.
#[derive(Clone, Debug, Serialize)]
pub struct BrokerDoctor {
    /// Stable-set crate name.
    pub member: String,
    /// Installed version, or `None` when absent.
    pub version: Option<String>,
    /// The socket the probe connects to, or `None` when HOME is unresolvable.
    pub socket: Option<PathBuf>,
    /// `healthy` | `down` | `unknown` | `not_installed` | `not_configured` | `n/a`.
    pub health: &'static str,
}

impl BrokerDoctor {
    /// Whether this row fails the doctor: the doctor's member rule, `down`.
    pub fn failed(&self) -> bool {
        self.health == health_str::DOWN
    }

    /// Whether the probe could not tell (#4847): `unknown`.
    pub fn undetermined(&self) -> bool {
        self.health == health_str::UNKNOWN
    }
}

/// Decide the broker's health word, running `probe` only when it can matter.
///
/// Why (#13675): a missing binary, a host with no launchd, or a binary whose
/// service was never installed has no broker to reach. Probing there would
/// report `down` for a state nothing promised, and turn the doctor degraded.
/// What: `not_installed`, `n/a` (not macOS) and `not_configured` (no plist)
/// return without calling `probe`. Otherwise `Serving` is `healthy`,
/// `NotServing` is `down`, and anything else is `unknown`.
/// Test: `tests::installed_and_reachable_is_healthy`,
/// `tests::installed_and_unreachable_is_down`, `tests::not_installed_never_probes`,
/// `tests::off_macos_and_unconfigured_never_probe`.
pub fn classify(facts: BrokerFacts, probe: impl FnOnce() -> SocketVerdict) -> &'static str {
    if !facts.installed {
        return health_str::NOT_INSTALLED;
    }
    if !facts.macos {
        return NOT_APPLICABLE;
    }
    if !facts.service_installed {
        return NOT_CONFIGURED;
    }
    match probe() {
        SocketVerdict::Serving => health_str::HEALTHY,
        SocketVerdict::NotServing => health_str::DOWN,
        _ => health_str::UNKNOWN,
    }
}

/// Connect once to `socket` and classify the outcome.
fn probe_at(socket: &Path) -> SocketVerdict {
    block_on(probe_socket_verdict(socket, CONNECT_TIMEOUT))
}

/// The broker's operator socket, `~/.trusty/browser/operator.sock`.
///
/// Why: `trusty-browser`'s `--state` defaults to `~/.trusty/browser`, and the
/// broker binds `operator.sock` there for the operator CLI
/// (crates/trusty-browser/src/broker.rs `SOCKETS`). A bare connect is answered
/// by the accept loop and touches no grant or pairing.
fn operator_socket() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".trusty/browser/operator.sock"))
}

/// Whether `name` names the browser broker's member (crate or binary).
pub fn is_broker_name(name: &str) -> bool {
    let (selected, _) = select_members(&[name.to_owned()]);
    selected.iter().any(|m| m.crate_name == BROWSER_MEMBER)
}

/// Gather the live facts and build the broker row.
///
/// Why / What: see the module doc; the decision itself is [`classify`].
/// Test: side-effecting (PATH, filesystem, socket); [`classify`] is tested.
pub fn diagnose_browser_broker() -> BrokerDoctor {
    let socket = operator_socket();
    let facts = BrokerFacts {
        installed: resolve_binary_path(BROWSER_MEMBER).is_some(),
        macos: cfg!(target_os = "macos"),
        service_installed: plist_path_for(BROWSER_MEMBER).is_some_and(|p| p.exists()),
    };
    let health = match &socket {
        Some(path) => classify(facts, || probe_at(path)),
        None => classify(facts, || SocketVerdict::Inconclusive),
    };
    BrokerDoctor {
        member: BROWSER_MEMBER.to_owned(),
        version: installed_version(BROWSER_MEMBER),
        socket,
        health,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIVE: BrokerFacts = BrokerFacts {
        installed: true,
        macos: true,
        service_installed: true,
    };

    /// Why (#13675): a serving broker is the healthy case.
    /// What: a bound, listening socket reads `healthy`.
    /// Test: This is the test.
    #[test]
    fn installed_and_reachable_is_healthy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("operator.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
        assert_eq!(classify(LIVE, || probe_at(&sock)), health_str::HEALTHY);
    }

    /// Why (#13675): a configured broker that is not serving must read `down`,
    /// the word the doctor's member rule fails on.
    /// What: a missing socket file and a stale one (bound, never listening)
    /// both read `down`.
    /// Test: This is the test.
    #[test]
    fn installed_and_unreachable_is_down() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("operator.sock");
        assert_eq!(classify(LIVE, || probe_at(&missing)), health_str::DOWN);
        let stale = dir.path().join("stale.sock");
        let _held = crate::commands::test_support::stale_socket(&stale);
        assert_eq!(classify(LIVE, || probe_at(&stale)), health_str::DOWN);
    }

    /// Why (#13675): with no binary there is no broker; a connect would be
    /// noise and must not happen.
    /// What: `not_installed`, and the probe closure is never called.
    /// Test: This is the test.
    #[test]
    fn not_installed_never_probes() {
        let facts = BrokerFacts {
            installed: false,
            ..LIVE
        };
        let health = classify(facts, || panic!("probed a broker that is not installed"));
        assert_eq!(health, health_str::NOT_INSTALLED);
    }

    /// Why (#13675): off macOS there is no broker service, and on macOS a
    /// binary without `install-service` has none either; neither is a failure.
    /// What: `n/a` and `not_configured`, neither probing.
    /// Test: This is the test.
    #[test]
    fn off_macos_and_unconfigured_never_probe() {
        let off_mac = BrokerFacts {
            macos: false,
            ..LIVE
        };
        assert_eq!(
            classify(off_mac, || panic!("probed off macOS")),
            NOT_APPLICABLE
        );
        let unconfigured = BrokerFacts {
            service_installed: false,
            ..LIVE
        };
        let health = classify(unconfigured, || panic!("probed an unconfigured broker"));
        assert_eq!(health, NOT_CONFIGURED);
    }

    /// Why: `tctl stack doctor trusty-browser-mcp` must find the same row.
    /// What: both binary names match; a daemon member does not.
    /// Test: This is the test.
    #[test]
    fn broker_names_resolve_through_the_stable_set() {
        assert!(is_broker_name("trusty-browser"));
        assert!(is_broker_name("trusty-browser-mcp"));
        assert!(!is_broker_name("trusty-search"));
    }
}
