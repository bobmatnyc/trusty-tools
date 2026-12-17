//! Tests for `browser_service.rs` (#13675). No test runs the real
//! `trusty-browser` or `launchctl`; the runner is a closure or a fake script.

use std::cell::Cell;
use std::path::Path;

use super::*;

const EXE: &str = "/bin/dir/trusty-browser";

/// macOS, a plist, a new binary tctl attested: the one case that runs.
fn facts() -> Facts {
    Facts {
        macos: true,
        placed_new: true,
        plist: true,
        attested: true,
    }
}

/// [`restart`] over a runner that counts its calls and answers `answer`.
fn run_with(f: Facts, answer: Result<(), String>) -> (Step, u32) {
    let calls = Cell::new(0);
    let step = restart(Path::new(EXE), f, |exe, args| {
        calls.set(calls.get() + 1);
        assert_eq!(exe, Path::new(EXE));
        assert_eq!(args, INSTALL_SERVICE_ARGS);
        answer
    });
    (step, calls.get())
}

/// Why (#13675): the broker restarts on a new binary and on nothing else.
/// What: every `Facts` combination maps to its plan: off macOS `Skip`; no
/// plist `Hint`; unchanged `Skip`; unattested `Unsigned`; else `Run`.
/// Test: This is the test.
#[test]
fn plan_runs_only_for_a_new_attested_binary_with_a_plist() {
    for macos in [false, true] {
        for plist in [false, true] {
            for placed_new in [false, true] {
                for attested in [false, true] {
                    let f = Facts {
                        macos,
                        placed_new,
                        plist,
                        attested,
                    };
                    let want = match (macos, plist, placed_new, attested) {
                        (false, ..) => Plan::Skip,
                        (true, false, ..) => Plan::Hint,
                        (true, true, false, _) => Plan::Skip,
                        (true, true, true, false) => Plan::Unsigned,
                        (true, true, true, true) => Plan::Run,
                    };
                    assert_eq!(plan(f), want, "{f:?}");
                }
            }
        }
    }
}

/// Why (#13675, "Restart on change"): a placed new binary must reach the
/// running broker.
/// What: `install-service --no-sign` runs once against the placed path; the
/// step is clean and says the broker restarted.
/// Test: This is the test.
#[test]
fn a_new_binary_restarts_the_broker() {
    let (step, calls) = run_with(facts(), Ok(()));
    assert_eq!(calls, 1);
    assert!(step.ok);
    assert!(
        step.line
            .contains("restarted the com.trusty.browser broker"),
        "{}",
        step.line
    );
}

/// Why (#13675): an already-current binary must not bounce a working broker.
/// What: `placed_new: false` runs nothing and prints nothing.
/// Test: This is the test.
#[test]
fn an_unchanged_binary_runs_nothing() {
    let (step, calls) = run_with(
        Facts {
            placed_new: false,
            ..facts()
        },
        Ok(()),
    );
    assert_eq!(calls, 0);
    assert_eq!(step, Step::quiet());
}

/// Why (#13675): tctl never installs the broker service the operator did
/// not ask for, but names the command that does.
/// What: no plist, new binary or not, runs nothing; the clean line names
/// `<exe> install-service`.
/// Test: This is the test.
#[test]
fn no_plist_prints_the_next_step_and_runs_nothing() {
    for placed_new in [false, true] {
        let (step, calls) = run_with(
            Facts {
                plist: false,
                placed_new,
                ..facts()
            },
            Ok(()),
        );
        assert_eq!(calls, 0);
        assert!(step.ok);
        assert!(
            step.line
                .contains("run `/bin/dir/trusty-browser install-service`"),
            "{}",
            step.line
        );
    }
}

/// Why (#13675, fail-open guard): a failed or refused `install-service` leaves
/// the old binary running; reporting that as success is the defect this step
/// exists to prevent. Downgrading the `Err` arm to a clean step fails here.
/// What: an `Err` from the runner is `ok: false`; the line says NOT restarted,
/// carries the cause, and names the retry command.
/// Test: This is the test.
#[test]
fn a_failed_install_service_is_never_reported_clean() {
    let (step, calls) = run_with(
        facts(),
        Err("exited with exit status: 1: A different launchd job owns com.trusty.browser".into()),
    );
    assert_eq!(calls, 1);
    assert!(!step.ok, "a failed restart must not be clean");
    assert!(step.line.contains("NOT restarted"), "{}", step.line);
    assert!(!step.line.contains("restarted the"), "{}", step.line);
    assert!(
        step.line.contains("A different launchd job owns"),
        "{}",
        step.line
    );
    assert!(
        step.line
            .contains("next: run `/bin/dir/trusty-browser install-service --no-sign`"),
        "{}",
        step.line
    );
}

/// Why (#13675): a binary tctl could not sign would run ad-hoc under launchd,
/// where a Keychain prompt hangs the broker; the step registers nothing.
/// What: `attested: false` runs nothing, is `ok: false`, and names
/// `install-service`.
/// Test: This is the test.
#[test]
fn an_unsigned_new_binary_is_not_registered() {
    let (step, calls) = run_with(
        Facts {
            attested: false,
            ..facts()
        },
        Ok(()),
    );
    assert_eq!(calls, 0);
    assert!(!step.ok);
    assert!(step.line.contains("NOT restarted"), "{}", step.line);
    assert!(
        step.line
            .contains("next: run `/bin/dir/trusty-browser install-service`"),
        "{}",
        step.line
    );
}

/// Why (#13675): launchd exists only on macOS; `install-service` refuses
/// elsewhere.
/// What: `macos: false` runs nothing and prints nothing, whatever else holds.
/// Test: This is the test.
#[test]
fn off_macos_runs_nothing() {
    for plist in [false, true] {
        let (step, calls) = run_with(
            Facts {
                macos: false,
                plist,
                ..facts()
            },
            Ok(()),
        );
        assert_eq!(calls, 0);
        assert_eq!(step, Step::quiet());
    }
}

/// Why (#13675): `--no-sign` prints "the binary is not Developer ID signed",
/// false for a binary tctl attested; the cause must be the real error.
/// What: a fake `trusty-browser` prints that warning and an error, exits 1;
/// the `Err` names the error and the status, not the warning.
/// Test: This is the test.
#[cfg(unix)]
#[test]
fn run_install_service_drops_the_no_sign_warning_from_the_cause() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("trusty-browser");
    crate::commands::test_support::write_exec_script(
        &exe,
        "#!/bin/sh\necho 'warning: --no-sign: the binary is not Developer ID signed' >&2\n\
         echo 'error: A different launchd job owns com.trusty.browser' >&2\nexit 1\n",
    );
    let why = run_install_service(&exe, &INSTALL_SERVICE_ARGS).expect_err("exit 1 is Err");
    assert!(why.contains("A different launchd job owns"), "{why}");
    assert!(why.contains("exit status: 1"), "{why}");
    assert!(!why.contains("--no-sign"), "{why}");
}

/// What: a fake `trusty-browser` that exits 0 is `Ok`, and it received
/// exactly `install-service --no-sign`.
/// Test: This is the test.
#[cfg(unix)]
#[test]
fn run_install_service_is_ok_on_exit_zero() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("trusty-browser");
    let args = dir.path().join("args");
    crate::commands::test_support::write_exec_script(
        &exe,
        &format!("#!/bin/sh\necho \"$*\" > '{}'\nexit 0\n", args.display()),
    );
    assert_eq!(run_install_service(&exe, &INSTALL_SERVICE_ARGS), Ok(()));
    let got = std::fs::read_to_string(&args).expect("args recorded");
    assert_eq!(got.trim(), "install-service --no-sign");
}
