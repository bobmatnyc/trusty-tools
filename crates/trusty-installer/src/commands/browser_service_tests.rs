//! Tests for `browser_service.rs` (#13675). No test runs the real
//! `trusty-browser` or `launchctl`; the runner is a closure or a fake script.

use std::cell::Cell;
use std::path::Path;

use super::*;

const EXE: &str = "/bin/dir/trusty-browser";

/// macOS, a plist, a new binary tctl attested: a case that runs.
fn facts() -> Facts {
    Facts {
        macos: true,
        placed_new: true,
        plist: true,
        signing: Attestation::Attested,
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

/// Every sign-step result the plan can see.
const SIGNINGS: [Attestation; 4] = [
    Attestation::Attested,
    Attestation::NoIdentity,
    Attestation::Partial {
        host_identity: true,
    },
    Attestation::Partial {
        host_identity: false,
    },
];

/// Why (#13675): the broker restarts on a new binary and on nothing else.
/// What: every `Facts` combination maps to its plan: off macOS `Skip`; no
/// plist `Hint`; unchanged `Skip`; partly attested `Unsigned`; attested or
/// (owner ruling "Restart with --no-sign") no identity `Run`.
/// Test: This is the test.
#[test]
fn plan_runs_only_for_a_new_attested_binary_with_a_plist() {
    for macos in [false, true] {
        for plist in [false, true] {
            for placed_new in [false, true] {
                for signing in SIGNINGS {
                    let f = Facts {
                        macos,
                        placed_new,
                        plist,
                        signing,
                    };
                    let partial = matches!(signing, Attestation::Partial { .. });
                    let want = match (macos, plist, placed_new, partial) {
                        (false, ..) => Plan::Skip,
                        (true, false, ..) => Plan::Hint,
                        (true, true, false, _) => Plan::Skip,
                        (true, true, true, true) => Plan::Unsigned,
                        (true, true, true, false) => Plan::Run,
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
/// `<exe> install-service`, with `--no-sign` (#13675) when the host has no
/// identity and the binaries are not attested, the one form that works there.
/// Test: This is the test.
#[test]
fn no_plist_prints_the_next_step_and_runs_nothing() {
    for placed_new in [false, true] {
        for signing in SIGNINGS {
            let (step, calls) = run_with(
                Facts {
                    plist: false,
                    placed_new,
                    signing,
                    ..facts()
                },
                Ok(()),
            );
            assert_eq!(calls, 0);
            assert!(step.ok);
            let no_sign = matches!(
                signing,
                Attestation::NoIdentity
                    | Attestation::Partial {
                        host_identity: false
                    }
            );
            let want = if no_sign {
                "run `/bin/dir/trusty-browser install-service --no-sign`"
            } else {
                "run `/bin/dir/trusty-browser install-service`"
            };
            assert!(step.line.contains(want), "{signing:?}: {}", step.line);
        }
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

/// Why (#13675, owner ruling "Restart with --no-sign"): on a host with no
/// Developer ID identity every browser upgrade left the broker on the old
/// binary and named an `install-service` that refuses there.
/// What: `NoIdentity` runs `install-service --no-sign` once; `Ok` is a clean
/// restart, `Err` is `ok: false` naming `install-service --no-sign`.
/// Test: This is the test.
#[test]
fn a_no_identity_host_restarts_the_broker_with_no_sign() {
    let no_identity = Facts {
        signing: Attestation::NoIdentity,
        ..facts()
    };
    let (step, calls) = run_with(no_identity, Ok(()));
    assert_eq!(calls, 1);
    assert!(step.ok);
    assert!(step.line.contains("restarted the"), "{}", step.line);

    let (step, calls) = run_with(no_identity, Err("exited with exit status: 1".into()));
    assert_eq!(calls, 1);
    assert!(!step.ok, "a failed restart must not be clean");
    assert!(
        step.line
            .contains("next: run `/bin/dir/trusty-browser install-service --no-sign`"),
        "{}",
        step.line
    );
}

/// Why (#13675): a partial attestation of the two browser binaries (one
/// missing, or one signed and one not) registers nothing, as before.
/// What: `Partial` runs nothing and is `ok: false`; the next step carries
/// `--no-sign` only on a host with no identity.
/// Test: This is the test.
#[test]
fn a_partly_attested_new_binary_is_not_registered() {
    for (host_identity, next) in [
        (true, "next: run `/bin/dir/trusty-browser install-service`"),
        (
            false,
            "next: run `/bin/dir/trusty-browser install-service --no-sign`",
        ),
    ] {
        let (step, calls) = run_with(
            Facts {
                signing: Attestation::Partial { host_identity },
                ..facts()
            },
            Ok(()),
        );
        assert_eq!(calls, 0);
        assert!(!step.ok);
        assert!(step.line.contains("NOT restarted"), "{}", step.line);
        assert!(step.line.contains(next), "{}", step.line);
    }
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

/// What one [`converge`] run did: its step, and how often it ran `setup` and
/// `install-service`.
fn converge_with(
    f: Facts,
    caller: Caller,
    has: Support,
    setup: Result<BrokerRun, String>,
    service: Result<(), String>,
) -> (Step, u32, u32) {
    let (setups, services) = (Cell::new(0), Cell::new(0));
    let run = Programs {
        support: &|_| has.clone(),
        setup: &|exe| {
            assert_eq!(exe, Path::new(EXE));
            setups.set(setups.get() + 1);
            setup.clone()
        },
        install_service: &|_, args| {
            assert_eq!(args, INSTALL_SERVICE_ARGS);
            services.set(services.get() + 1);
            service.clone()
        },
    };
    let step = converge(Path::new(EXE), f, caller, &run);
    (step, setups.get(), services.get())
}

const CALLERS: [Caller; 3] = [Caller::BareInstall, Caller::NamedInstall, Caller::Upgrade];

/// Why (#14979): a run that stopped after it placed the binary left the old
/// broker running; the next run saw an unchanged version and did nothing.
/// What: an unchanged binary still gets the one broker step of `setup`, from
/// every caller. A repaired broker is reported, a failed repair is not ok.
/// Test: This is the test.
#[test]
fn a_new_binary_beside_an_old_broker_is_repaired_14979() {
    for caller in CALLERS {
        for placed_new in [false, true] {
            let f = Facts {
                placed_new,
                ..facts()
            };
            let (step, setups, services) =
                converge_with(f, caller, Support::Yes, Ok(BrokerRun::Started), Ok(()));
            assert!(step.ok, "{step:?}");
            assert!(
                step.line.contains("now runs the installed version"),
                "{step:?}"
            );
            assert_eq!((setups, services), (1, 0));

            let failed = Err("the broker did not start; see its log".to_owned());
            let (step, ..) = converge_with(f, caller, Support::Yes, failed, Ok(()));
            assert!(!step.ok, "{step:?}");
            assert!(step.line.contains("see its log"), "{step:?}");
            // Not `setup`: it would end at the same place again.
            assert!(
                step.line
                    .ends_with("next: run `/bin/dir/trusty-browser install-service`"),
                "{step:?}"
            );

            // A refusal of `setup` names the next action itself.
            let refused = "Setup is not finished. The broker gives no usable answer. Run X.";
            let (step, ..) =
                converge_with(f, caller, Support::Yes, Err(refused.to_owned()), Ok(()));
            assert!(!step.ok && step.line.ends_with(refused), "{step:?}");
        }
    }
}

/// What: a broker on the installed program is left alone: `install-service`,
/// which always restarts, never runs, and an unchanged run prints nothing.
/// Test: This is the test.
#[test]
fn a_current_broker_is_not_restarted_14979() {
    for placed_new in [false, true] {
        let f = Facts {
            placed_new,
            ..facts()
        };
        let current = Ok(BrokerRun::Current);
        let (step, _, services) = converge_with(f, Caller::Upgrade, Support::Yes, current, Ok(()));
        assert!(step.ok, "{step:?}");
        assert_eq!(services, 0);
        assert_eq!(step.line.is_empty(), !placed_new, "{step:?}");
    }
}

/// What: without a plist a bare install and an upgrade run nothing; the
/// upgrade names the command. A named install registers it. Off macOS no
/// caller runs anything.
/// Test: This is the test.
#[test]
fn only_a_named_install_registers_the_service_14979() {
    let no_plist = Facts {
        plist: false,
        placed_new: false,
        ..facts()
    };
    let started = || Ok(BrokerRun::Started);
    for caller in CALLERS {
        let (step, setups, services) =
            converge_with(no_plist, caller, Support::Yes, started(), Ok(()));
        assert!(step.ok, "{step:?}");
        let named = caller == Caller::NamedInstall;
        assert_eq!((setups, services), (u32::from(named), 0), "{caller:?}");
        assert_eq!(step.line.is_empty(), caller == Caller::BareInstall);

        let linux = Facts {
            macos: false,
            ..facts()
        };
        let (step, setups, services) =
            converge_with(linux, caller, Support::Yes, started(), Ok(()));
        assert_eq!((step, setups, services), (Step::quiet(), 0, 0));
    }
}

/// What: a release without `setup` gets `install-service` for a new binary and
/// for a new registration, its failure included. Beside an unchanged binary it
/// restarts nothing and says that the broker was not checked.
/// Test: This is the test.
#[test]
fn an_older_release_uses_install_service_14979() {
    let run = |placed_new, plist, service| {
        let f = Facts {
            placed_new,
            plist,
            ..facts()
        };
        converge_with(
            f,
            Caller::NamedInstall,
            Support::No,
            Err(String::new()),
            service,
        )
    };
    for (placed_new, plist) in [(true, true), (true, false), (false, false)] {
        let (step, setups, services) = run(placed_new, plist, Ok(()));
        assert!(step.ok, "{step:?}");
        assert_eq!((setups, services), (0, 1));
        let (step, ..) = run(placed_new, plist, Err("launchctl said no".to_owned()));
        assert!(!step.ok, "{step:?}");
        assert!(step.line.contains("launchctl said no"), "{step:?}");
    }
    let (step, setups, services) = run(false, true, Ok(()));
    assert_eq!((step.ok, setups, services), (true, 0, 0));
    assert!(step.line.contains("was not checked"), "{step:?}");
    assert!(step.line.contains("install-service"), "{step:?}");
}

/// What: when the release gave no clear answer, the cause is always in the
/// line; a new binary still gets its restart, an unchanged one fails the step.
/// Test: This is the test.
#[test]
fn an_unclear_release_is_reported_14979() {
    for (placed_new, runs) in [(true, 1), (false, 0)] {
        let f = Facts {
            placed_new,
            ..facts()
        };
        let unclear = Support::Unknown("killed at its deadline".to_owned());
        let (step, setups, services) =
            converge_with(f, Caller::Upgrade, unclear, Err(String::new()), Ok(()));
        assert_eq!((step.ok, setups, services), (placed_new, 0, runs));
        assert!(step.line.contains("killed at its deadline"), "{step:?}");
    }
}

/// What: when `setup` refuses a job that is not ours, its text with the path of
/// that job is in the line, and no other command runs.
/// Test: This is the test.
#[test]
fn a_foreign_job_is_named_and_left_alone_14979() {
    let why = "Setup is not finished. A different launchd job owns com.trusty.browser \
               (/opt/other.plist). Nothing was changed.";
    for caller in CALLERS {
        let (step, _, services) =
            converge_with(facts(), caller, Support::Yes, Err(why.to_owned()), Ok(()));
        assert!(!step.ok, "{step:?}");
        assert!(step.line.contains("/opt/other.plist"), "{step:?}");
        assert!(!step.line.contains("next: run"), "{step:?}");
        assert_eq!(services, 0);
    }
}

/// What: with partly signed binaries no program runs. A new binary or a new
/// registration fails the step; an unchanged one is reported as not checked.
/// Test: This is the test.
#[test]
fn partly_signed_binaries_register_nothing_14979() {
    for (placed_new, plist, ok) in [
        (true, true, false),
        (true, false, false),
        (false, false, false),
        (false, true, true),
    ] {
        let f = Facts {
            placed_new,
            plist,
            signing: Attestation::Partial {
                host_identity: true,
            },
            ..facts()
        };
        let started = Ok(BrokerRun::Started);
        let (step, setups, services) =
            converge_with(f, Caller::NamedInstall, Support::Yes, started, Ok(()));
        assert_eq!((step.ok, setups, services), (ok, 0, 0), "{f:?}");
        assert!(step.line.contains("only part"), "{step:?}");
    }
}
