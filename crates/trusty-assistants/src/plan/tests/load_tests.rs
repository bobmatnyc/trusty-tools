//! Loading the `ta` LaunchAgent (#13141), against a fake launchctl.
//! No test here runs the real `launchctl`.
//! Test: this file IS the test.

use std::cell::RefCell;
use std::path::PathBuf;
use std::time::Duration;

use crate::plan::load::{
    Launchctl, LoadError, LoadTarget, Step, dry_run_lines, load_with, plan_steps, plist_changed,
};

/// A launchd that holds one job and records every call.
#[derive(Default)]
struct FakeLaunchctl {
    loaded: RefCell<bool>,
    /// `bootout` leaves the job loaded (a job that will not exit).
    sticky: bool,
    /// `bootstrap` fails as launchctl does on an I/O error.
    fail_bootstrap: bool,
    calls: RefCell<Vec<String>>,
}

impl FakeLaunchctl {
    fn loaded() -> Self {
        Self {
            loaded: RefCell::new(true),
            ..Self::default()
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

impl Launchctl for FakeLaunchctl {
    fn is_loaded(&self, service: &str) -> Result<bool, LoadError> {
        self.calls
            .borrow_mut()
            .push(format!("launchctl print {service}"));
        Ok(*self.loaded.borrow())
    }

    fn run(&self, step: &Step) -> Result<(), LoadError> {
        self.calls.borrow_mut().push(step.command_line());
        match step {
            Step::Bootout { .. } => {
                if !self.sticky {
                    *self.loaded.borrow_mut() = false;
                }
                Ok(())
            }
            Step::Bootstrap { .. } if self.fail_bootstrap => Err(LoadError::Failed {
                command: step.command_line(),
                status: "exit status: 5".to_string(),
                stderr: "Bootstrap failed: 5: Input/output error".to_string(),
            }),
            Step::Bootstrap { .. } => {
                *self.loaded.borrow_mut() = true;
                Ok(())
            }
        }
    }
}

fn target(changed: bool) -> LoadTarget {
    LoadTarget {
        uid: 501,
        label: "com.trusty.assistants.plan".to_string(),
        plist: PathBuf::from("/h/Library/LaunchAgents/com.trusty.assistants.plan.plist"),
        changed,
        restart: false,
    }
}

/// The plist is unchanged but the `ta` binary was replaced (`--restart`).
fn restart_target() -> LoadTarget {
    LoadTarget {
        restart: true,
        ..target(false)
    }
}

const PRINT: &str = "launchctl print gui/501/com.trusty.assistants.plan";
const BOOTOUT: &str = "launchctl bootout gui/501/com.trusty.assistants.plan";
const BOOTSTRAP: &str =
    "launchctl bootstrap gui/501 /h/Library/LaunchAgents/com.trusty.assistants.plan.plist";

#[test]
fn the_three_cases_decide_the_steps() {
    let lines = |loaded, changed| -> Vec<String> {
        plan_steps(loaded, &target(changed))
            .iter()
            .map(Step::command_line)
            .collect()
    };
    assert_eq!(lines(false, false), [BOOTSTRAP], "not loaded");
    assert_eq!(lines(false, true), [BOOTSTRAP], "not loaded, new plist");
    assert!(lines(true, false).is_empty(), "loaded and unchanged");
    assert_eq!(
        lines(true, true),
        [BOOTOUT, BOOTSTRAP],
        "loaded and changed"
    );
}

/// Not loaded: one bootstrap; a second run with the same plist does nothing.
#[test]
fn not_loaded_bootstraps_once() {
    let ctl = FakeLaunchctl::default();
    let steps = load_with(&ctl, &target(true), Duration::ZERO).expect("load");
    assert_eq!(steps.len(), 1);
    assert_eq!(ctl.calls(), [PRINT, BOOTSTRAP]);

    let again = load_with(&ctl, &target(false), Duration::ZERO).expect("second run");
    assert!(again.is_empty(), "no second load");
    assert_eq!(ctl.calls(), [PRINT, BOOTSTRAP, PRINT]);
}

/// Loaded from the same plist: only the probe runs.
#[test]
fn loaded_and_unchanged_runs_nothing() {
    let ctl = FakeLaunchctl::loaded();
    let steps = load_with(&ctl, &target(false), Duration::ZERO).expect("load");
    assert!(steps.is_empty());
    assert_eq!(ctl.calls(), [PRINT]);
}

/// Loaded and the plist changed: bootout, wait until gone, bootstrap. Never
/// a bare kickstart, which keeps the old environment.
#[test]
fn loaded_and_changed_boots_out_then_bootstraps() {
    let ctl = FakeLaunchctl::loaded();
    let steps = load_with(&ctl, &target(true), Duration::ZERO).expect("load");
    assert_eq!(steps.len(), 2);
    assert_eq!(ctl.calls(), [PRINT, BOOTOUT, PRINT, BOOTSTRAP]);
    assert!(*ctl.loaded.borrow());
}

/// #13141: a reinstall that replaced the binary restarts a loaded job with
/// an unchanged plist through the same bootout, wait, bootstrap path.
#[test]
fn loaded_unchanged_and_restart_boots_out_then_bootstraps() {
    let ctl = FakeLaunchctl::loaded();
    let steps = load_with(&ctl, &restart_target(), Duration::ZERO).expect("load");
    assert_eq!(steps.len(), 2);
    assert_eq!(ctl.calls(), [PRINT, BOOTOUT, PRINT, BOOTSTRAP]);
    assert!(*ctl.loaded.borrow());
}

/// #13141: `--restart` on a job that is not loaded is one bootstrap.
#[test]
fn not_loaded_and_restart_bootstraps_once() {
    let ctl = FakeLaunchctl::default();
    let steps = load_with(&ctl, &restart_target(), Duration::ZERO).expect("load");
    assert_eq!(steps.len(), 1);
    assert_eq!(ctl.calls(), [PRINT, BOOTSTRAP]);
}

#[test]
fn a_job_still_loaded_after_bootout_is_not_bootstrapped() {
    let ctl = FakeLaunchctl {
        sticky: true,
        ..FakeLaunchctl::loaded()
    };
    let err = load_with(&ctl, &target(true), Duration::ZERO).expect_err("still loaded");
    assert!(matches!(err, LoadError::StillLoaded { .. }), "{err}");
    assert!(!ctl.calls().iter().any(|c| c == BOOTSTRAP));
}

#[test]
fn a_failed_bootstrap_is_an_error() {
    let ctl = FakeLaunchctl {
        fail_bootstrap: true,
        ..FakeLaunchctl::default()
    };
    let err = load_with(&ctl, &target(true), Duration::ZERO).expect_err("failed");
    assert!(err.to_string().contains("Input/output error"), "{err}");
}

#[test]
fn a_missing_or_different_plist_is_changed() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("a.plist");
    assert!(plist_changed(&path, "<plist/>"), "missing");
    std::fs::write(&path, "<plist/>").expect("write");
    assert!(!plist_changed(&path, "<plist/>"), "same bytes");
    assert!(plist_changed(&path, "<plist></plist>"), "different bytes");
}

#[test]
fn dry_run_names_every_step() {
    let changed = dry_run_lines(&target(true)).join("\n");
    assert!(changed.contains(PRINT), "{changed}");
    assert!(
        changed.contains(&format!("if not loaded: {BOOTSTRAP}")),
        "{changed}"
    );
    assert!(
        changed.contains(&format!("if loaded: {BOOTOUT}, then {BOOTSTRAP}")),
        "{changed}"
    );
    let unchanged = dry_run_lines(&target(false)).join("\n");
    assert!(unchanged.contains("if loaded: nothing"), "{unchanged}");
    // #13141: `--dry-run --restart` prints the restart steps.
    let restart = dry_run_lines(&restart_target()).join("\n");
    assert!(restart.contains("--restart"), "{restart}");
    assert!(
        restart.contains(&format!("if loaded: {BOOTOUT}, then {BOOTSTRAP}")),
        "{restart}"
    );
}
