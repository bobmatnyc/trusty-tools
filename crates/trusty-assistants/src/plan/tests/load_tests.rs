//! Loading the `ta` LaunchAgent (#13141), against a fake launchctl.
//! No test here runs the real `launchctl`.
//! Test: this file IS the test.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::plan::load::{
    Launchctl, LoadError, LoadStamp, LoadTarget, Step, changed_since_load, dry_run_lines,
    load_recorded_with, load_with, plan_steps, stamp_path,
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

const RENDERED: &str = "<plist>plan</plist>\n";

/// A home with a `ta` binary holding `body`; the stamp path under it.
fn home_with_ta(body: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let home = tempfile::tempdir().expect("home");
    let ta = home.path().join("bin/ta");
    std::fs::create_dir_all(ta.parent().expect("bin")).expect("mkdir");
    std::fs::write(&ta, body).expect("ta");
    let stamp = stamp_path(home.path(), "com.trusty.assistants.plan");
    (home, ta, stamp)
}

/// One `install-agent --load` decision and run: the stamp decides `changed`.
fn run_load(
    ctl: &FakeLaunchctl,
    ta: &Path,
    stamp: &Path,
) -> (Result<Vec<Step>, LoadError>, LoadStamp) {
    let current = LoadStamp::of(RENDERED, ta).expect("stamp of");
    let target = target(changed_since_load(stamp, &current));
    let result = load_recorded_with(ctl, &target, stamp, &current, Duration::ZERO);
    (result, current)
}

fn lines(steps: &[Step]) -> Vec<String> {
    steps.iter().map(Step::command_line).collect()
}

/// #13141: the plist on disk already equals the render (a run without
/// `--load`, or a failed load, wrote it) but no load was recorded: a loaded
/// job is booted out and bootstrapped, not left on its old plist.
#[test]
fn loaded_with_the_plist_on_disk_but_no_stamp_reloads() {
    let (home, ta, stamp) = home_with_ta("ta-v1");
    let plist = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");
    std::fs::create_dir_all(plist.parent().expect("dir")).expect("mkdir");
    std::fs::write(&plist, RENDERED).expect("plist on disk");
    let ctl = FakeLaunchctl::loaded();
    let (result, current) = run_load(&ctl, &ta, &stamp);
    assert_eq!(lines(&result.expect("load")), [BOOTOUT, BOOTSTRAP]);
    assert_eq!(
        LoadStamp::read(&stamp),
        Some(current),
        "stamped after success"
    );
}

/// #13141: a `ta` replaced since the recorded load restarts a loaded job
/// whose plist did not change, with no `--restart` from the caller.
#[test]
fn a_replaced_ta_restarts_a_loaded_job() {
    let (_home, ta, stamp) = home_with_ta("ta-v1");
    let ctl = FakeLaunchctl::default();
    run_load(&ctl, &ta, &stamp).0.expect("first load");
    std::fs::write(&ta, "ta-v2").expect("replace ta");
    let (result, current) = run_load(&ctl, &ta, &stamp);
    assert_eq!(lines(&result.expect("reload")), [BOOTOUT, BOOTSTRAP]);
    assert_eq!(LoadStamp::read(&stamp), Some(current));
}

/// A recorded load: the re-run with the same plist and `ta` does nothing.
#[test]
fn a_successful_load_writes_the_stamp_and_the_rerun_does_nothing() {
    let (_home, ta, stamp) = home_with_ta("ta-v1");
    let ctl = FakeLaunchctl::default();
    let (first, current) = run_load(&ctl, &ta, &stamp);
    assert_eq!(lines(&first.expect("load")), [BOOTSTRAP]);
    assert_eq!(LoadStamp::read(&stamp), Some(current));
    let (again, _) = run_load(&ctl, &ta, &stamp);
    assert!(again.expect("rerun").is_empty());
    assert_eq!(ctl.calls(), [PRINT, BOOTSTRAP, PRINT]);
}

/// #13141: a failed bootstrap writes no stamp, and a bootout that leaves the
/// job loaded keeps the old one, so the next run reloads.
#[test]
fn a_failed_load_leaves_the_old_stamp() {
    let (_home, ta, stamp) = home_with_ta("ta-v1");
    let failing = FakeLaunchctl {
        fail_bootstrap: true,
        ..FakeLaunchctl::default()
    };
    run_load(&failing, &ta, &stamp)
        .0
        .expect_err("bootstrap fails");
    assert!(!stamp.exists(), "no stamp after a failed load");

    let (_, old) = run_load(&FakeLaunchctl::default(), &ta, &stamp);
    std::fs::write(&ta, "ta-v2").expect("replace ta");
    let sticky = FakeLaunchctl {
        sticky: true,
        ..FakeLaunchctl::loaded()
    };
    let (err, current) = run_load(&sticky, &ta, &stamp);
    assert!(matches!(err, Err(LoadError::StillLoaded { .. })));
    assert_eq!(LoadStamp::read(&stamp), Some(old), "old stamp kept");
    assert!(changed_since_load(&stamp, &current), "the next run reloads");
}

#[test]
fn a_stamp_round_trips_and_garbage_is_none() {
    let (_home, ta, stamp) = home_with_ta("ta-v1");
    assert_eq!(LoadStamp::read(&stamp), None, "missing");
    std::fs::create_dir_all(stamp.parent().expect("dir")).expect("mkdir");
    std::fs::write(&stamp, "plist-sha256=\nnot a stamp\n").expect("garbage");
    assert_eq!(LoadStamp::read(&stamp), None, "garbled");
    let (_, current) = run_load(&FakeLaunchctl::default(), &ta, &stamp);
    assert_eq!(LoadStamp::read(&stamp), Some(current), "round trip");
    let other = LoadStamp::of("<plist>other</plist>\n", &ta).expect("of");
    assert!(changed_since_load(&stamp, &other), "a different plist body");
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
