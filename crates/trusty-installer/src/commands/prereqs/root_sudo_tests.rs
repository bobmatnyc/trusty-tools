//! #13673 regression tests: the `--yes` prereq phase on Linux + apt runs the
//! tmux install bare as root and never execs `sudo` when it is absent.
//!
//! Why: as root in debian:stable (no `sudo` binary) the phase ran
//! `sudo apt-get install -y tmux`, which exited 127.
//! What: drive `run_prereq_phase_with` under `--yes` with a recording exec
//! seam and a `PlatformInfo` whose privilege is injected.
//! Test: this module.

use super::hints::{Os, PkgMgr, PlatformInfo};
use super::phase::{run_prereq_phase_with, PrereqPhaseConfig, PrereqPhaseResult};
use super::privilege::Privilege;
use std::cell::RefCell;

fn linux_apt(privilege: Privilege) -> PlatformInfo {
    PlatformInfo {
        os: Os::Linux,
        pkg_mgr: Some(PkgMgr::Apt),
        npm_available: false,
        privilege,
    }
}

/// Run the `--yes` phase for trusty-mpm with nothing on PATH; return the
/// result and every command the exec seam received.
fn run_yes(platform: &PlatformInfo) -> (PrereqPhaseResult, Vec<String>) {
    let selected = vec!["trusty-mpm".to_owned()];
    let config = PrereqPhaseConfig {
        selected: &selected,
        yes: true,
        json: false,
    };
    let ran: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let result = run_prereq_phase_with(
        &config,
        platform,
        &[],
        &|_| false,
        &|_| None,
        &|cmd| {
            ran.borrow_mut().push(cmd.to_owned());
            Ok(())
        },
        &|| false,
        &|_| false,
    );
    (result, ran.into_inner())
}

/// Why: #13673 acceptance 1 — as root the install runs with no `sudo`.
/// What: privilege `Root`; asserts the only command run is the bare apt-get.
/// Test: this test.
#[test]
fn yes_as_root_runs_apt_get_without_sudo() {
    let (_, ran) = run_yes(&linux_apt(Privilege::Root));
    assert_eq!(ran, vec!["apt-get install -y tmux".to_owned()]);
}

/// Why: #13673 acceptance 3 — non-root with `sudo` is unchanged.
/// What: privilege `Sudo`; asserts the only command run is `sudo apt-get`.
/// Test: this test.
#[test]
fn yes_non_root_with_sudo_runs_sudo_apt_get() {
    let (_, ran) = run_yes(&linux_apt(Privilege::Sudo));
    assert_eq!(ran, vec!["sudo apt-get install -y tmux".to_owned()]);
}

/// Why: #13673 acceptance 2 — not root and no `sudo`: nothing execs `sudo`,
/// and tmux stays missing with a message naming root and the command.
/// What: privilege `Unavailable`; asserts the exec seam ran nothing and the
/// tmux `Missing.hint` is the exact privilege message, with no `detail`.
/// Test: this test.
#[test]
fn yes_without_root_or_sudo_runs_nothing_and_names_privilege() {
    let (result, ran) = run_yes(&linux_apt(Privilege::Unavailable));
    assert!(ran.is_empty(), "nothing may be exec'd: {ran:?}");
    let tmux = result
        .still_missing
        .iter()
        .find(|m| m.binary == "tmux")
        .expect("tmux must stay missing");
    assert_eq!(
        tmux.hint,
        "tmux: installing this needs root privileges, but tctl is not running as \
         root and `sudo` is not on PATH; run `apt-get install -y tmux` as root"
    );
    assert_eq!(tmux.detail, None);
}
