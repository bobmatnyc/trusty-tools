//! Tests for the `console_launchd` doctor row and repair (#12849).
//!
//! Every `launchctl` call goes to [`Script`], a scripted runner that records
//! its arguments; no test reads or changes the real GUI domain. Plists are temp
//! files.

use std::cell::RefCell;

use super::*;

const LABEL: &str = "com.trusty.console";

/// The plist a hand edit left on the Studio: serve arguments `service install`
/// does not write.
const HAND_EDITED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.trusty.console</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/someone/.cargo/bin/trusty-console</string>
    <string>serve</string>
    <string>--tailscale</string>
    <string>--http</string>
    <string>127.0.0.1:7788</string>
  </array>
</dict>
</plist>
"#;

fn ok(stdout: &str) -> Result<LaunchctlOutput, String> {
    Ok(LaunchctlOutput {
        success: true,
        stdout: stdout.to_string(),
        stderr: String::new(),
    })
}

fn failed(stderr: &str) -> Result<LaunchctlOutput, String> {
    Ok(LaunchctlOutput {
        success: false,
        stdout: String::new(),
        stderr: stderr.to_string(),
    })
}

/// A scripted `launchctl`: answers by verb, records every call in order.
struct Script {
    disabled_listing: Result<LaunchctlOutput, String>,
    /// Answers to `print`, consumed in order; the last one repeats.
    prints: RefCell<Vec<Result<LaunchctlOutput, String>>>,
    enable: Result<LaunchctlOutput, String>,
    bootstrap: Result<LaunchctlOutput, String>,
    calls: RefCell<Vec<Vec<String>>>,
}

impl Script {
    fn new(disabled: bool, loaded: bool) -> Self {
        let value = if disabled { "disabled" } else { "enabled" };
        let listing = format!(
            "disabled services = {{\n\t\"com.apple.Siri.agent\" => disabled\n\t\"{LABEL}\" => {value}\n}}\n"
        );
        let print = if loaded {
            ok("com.trusty.console = {\n\tstate = running\n\tpid = 4242\n}\n")
        } else {
            failed("Could not find service \"com.trusty.console\" in domain for user gui: 501")
        };
        Self {
            disabled_listing: ok(&listing),
            prints: RefCell::new(vec![print]),
            enable: ok(""),
            bootstrap: ok(""),
            calls: RefCell::new(Vec::new()),
        }
    }

    /// Answer `print` with `answers` in order (the last repeats).
    fn prints(self, answers: Vec<Result<LaunchctlOutput, String>>) -> Self {
        *self.prints.borrow_mut() = answers;
        self
    }

    /// The verbs called, in order.
    fn verbs(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|c| c[0].clone()).collect()
    }
}

impl Launchctl for Script {
    fn run(&self, args: &[String]) -> Result<LaunchctlOutput, String> {
        self.calls.borrow_mut().push(args.to_vec());
        match args[0].as_str() {
            "print-disabled" => self.disabled_listing.clone(),
            "print" => {
                let mut prints = self.prints.borrow_mut();
                if prints.len() > 1 {
                    prints.remove(0)
                } else {
                    prints[0].clone()
                }
            }
            "enable" => self.enable.clone(),
            "bootstrap" => self.bootstrap.clone(),
            other => panic!("unexpected launchctl verb {other}"),
        }
    }
}

/// A console job whose plist lives in `dir`; written with `plist` when `Some`.
fn job_in(dir: &Path, plist: Option<&str>) -> ConsoleJob {
    let path = dir.join(format!("{LABEL}.plist"));
    if let Some(xml) = plist {
        std::fs::write(&path, xml).expect("write fixture plist");
    }
    ConsoleJob {
        label: LABEL.to_string(),
        uid: 501,
        plist: path,
    }
}

fn no_install() -> Result<(), String> {
    panic!("an existing plist must never be reinstalled")
}

#[test]
fn print_disabled_parses_both_vocabularies() {
    let current = "disabled services = {\n\t\"com.trusty.console\" => disabled\n}\n";
    let older = "disabled services = {\n\t\"com.trusty.console\" => true\n}\n";
    let enabled = "disabled services = {\n\t\"com.trusty.console\" => enabled\n}\n";
    let older_enabled = "disabled services = {\n\t\"com.trusty.console\" => false\n}\n";
    assert!(label_is_disabled(current, LABEL));
    assert!(label_is_disabled(older, LABEL));
    assert!(!label_is_disabled(enabled, LABEL));
    assert!(!label_is_disabled(older_enabled, LABEL));
}

#[test]
fn print_disabled_ignores_other_blocks_and_labels() {
    let listing = "disabled services = {\n\t\"com.trusty.console.old\" => disabled\n}\n\n\
                   login item associations = {\n\t\"com.trusty.console\" => disabled\n}\n";
    assert!(!label_is_disabled(listing, LABEL));
    assert!(!label_is_disabled("", LABEL));
}

#[test]
fn probe_reads_disabled_and_loaded_through_the_seam() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let lc = Script::new(true, true);
    let p = probe_job(&lc, &job, true).expect("probe");
    assert_eq!(
        p,
        JobProbe {
            plist_present: true,
            disabled: true,
            loaded: true,
            pid: Some(4242),
            binary_present: true,
        }
    );
    assert_eq!(
        *lc.calls.borrow(),
        vec![
            vec!["print-disabled".to_string(), "gui/501".to_string()],
            vec!["print".to_string(), format!("gui/501/{LABEL}")],
        ]
    );
}

/// #12849 AC1 regression: the job that kept the console down after a reboot.
#[test]
fn disabled_job_is_a_fail_row_naming_the_fix() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let probe = probe_job(&Script::new(true, false), &job, true);
    assert_eq!(probe.as_ref().map(JobProbe::state), Ok(JobState::Disabled));
    let row = build_check(&job, &probe);
    assert_eq!(row.name, CHECK_NAME);
    assert_eq!(row.status, CheckStatus::Fail, "{}", row.message);
    assert!(
        row.message.contains("is disabled in gui/501"),
        "{}",
        row.message
    );
    assert!(row.message.contains(FIX_HINT), "{}", row.message);
}

#[test]
fn state_ranks_missing_then_disabled_then_unloaded() {
    let p = |plist_present, disabled, loaded, binary_present| JobProbe {
        plist_present,
        disabled,
        loaded,
        pid: None,
        binary_present,
    };
    assert_eq!(
        p(false, false, false, false).state(),
        JobState::NotInstalled
    );
    assert_eq!(p(false, true, false, true).state(), JobState::PlistMissing);
    assert_eq!(p(true, true, true, true).state(), JobState::Disabled);
    assert_eq!(p(true, false, false, true).state(), JobState::NotLoaded);
    assert_eq!(p(true, false, true, true).state(), JobState::Loaded);
}

#[test]
fn each_state_gets_its_own_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let present = job_in(dir.path(), Some(HAND_EDITED));
    let other = tempfile::tempdir().expect("tempdir");
    let missing = job_in(other.path(), None);
    let row = |job: &ConsoleJob, lc: Script, bin: bool| build_check(job, &probe_job(&lc, job, bin));

    let r = row(&missing, Script::new(false, false), true);
    assert_eq!(r.status, CheckStatus::Warn, "{}", r.message);
    assert!(r.message.contains("no LaunchAgent plist"), "{}", r.message);

    let r = row(&present, Script::new(false, false), true);
    assert_eq!(r.status, CheckStatus::Warn, "{}", r.message);
    assert!(r.message.contains("is not loaded"), "{}", r.message);

    let r = row(&present, Script::new(false, true), true);
    assert_eq!(r.status, CheckStatus::Ok, "{}", r.message);
    assert!(r.message.contains("running (pid 4242)"), "{}", r.message);

    let r = row(&missing, Script::new(false, false), false);
    assert_eq!(r.status, CheckStatus::Ok, "{}", r.message);
    assert!(r.message.contains("not installed"), "{}", r.message);
}

#[test]
fn a_failed_print_disabled_is_an_unknown_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let mut lc = Script::new(false, true);
    lc.disabled_listing = failed("Operation not permitted");
    let probe = probe_job(&lc, &job, true);
    let row = build_check(&job, &probe);
    assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
    assert!(
        row.message.contains("Operation not permitted"),
        "{}",
        row.message
    );
}

/// #12849 AC1 regression: a bootstrap of a disabled label fails, so enable runs
/// first.
#[test]
fn restore_enables_before_it_bootstraps() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let lc = Script::new(true, false);
    let probe = probe_job(&lc, &job, true);
    // After the bootstrap, launchd has the label.
    let lc = lc.prints(vec![ok("pid = 7")]);
    lc.calls.borrow_mut().clear();

    let steps = repair_with(&lc, &job, &probe, &no_install, RepairMode::Apply);

    assert_eq!(lc.verbs(), vec!["enable", "bootstrap", "print"]);
    assert_eq!(
        lc.calls.borrow()[0],
        vec!["enable".to_string(), format!("gui/501/{LABEL}")]
    );
    assert_eq!(
        lc.calls.borrow()[1],
        vec![
            "bootstrap".to_string(),
            "gui/501".to_string(),
            job.plist.to_string_lossy().into_owned(),
        ]
    );
    assert_eq!(steps.len(), 2, "{steps:?}");
    assert!(steps.iter().all(RepairStep::changed), "{steps:?}");
}

/// #12849 Fail-Open regression: launchctl's refusal is reported, never "fixed".
#[test]
fn a_failed_bootstrap_is_not_reported_fixed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let mut lc = Script::new(false, false);
    lc.bootstrap = failed("Bootstrap failed: 5: Input/output error");
    let probe = probe_job(&lc, &job, true);

    let steps = repair_with(&lc, &job, &probe, &no_install, RepairMode::Apply);

    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(!steps[0].changed(), "{steps:?}");
    match &steps[0].status {
        StepStatus::Failed(why) => {
            assert!(
                why.contains("Bootstrap failed: 5: Input/output error"),
                "{why}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[test]
fn a_failed_enable_stops_the_restore() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let mut lc = Script::new(true, false);
    lc.enable = failed("Not privileged to set domain overrides.");
    let probe = probe_job(&lc, &job, true);
    lc.calls.borrow_mut().clear();

    let steps = repair_with(&lc, &job, &probe, &no_install, RepairMode::Apply);

    assert_eq!(
        lc.verbs(),
        vec!["enable"],
        "no bootstrap after a failed enable"
    );
    assert!(
        matches!(&steps[0].status, StepStatus::Failed(w) if w.contains("Not privileged")),
        "{steps:?}"
    );
    assert!(
        matches!(steps[1].status, StepStatus::Refused(_)),
        "{steps:?}"
    );
    assert!(steps.iter().all(|s| !s.changed()), "{steps:?}");
}

#[test]
fn a_zero_exit_bootstrap_that_did_not_load_is_failed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let lc = Script::new(false, false);
    let probe = probe_job(&lc, &job, true);

    let steps = repair_with(&lc, &job, &probe, &no_install, RepairMode::Apply);

    assert!(
        matches!(&steps[0].status, StepStatus::Failed(w) if w.contains("still not loaded")),
        "{steps:?}"
    );
}

/// #12849 keep-arguments regression: restoring an existing plist only enables
/// and bootstraps it; the hand-set serve arguments stay byte-for-byte.
#[test]
fn restore_leaves_an_existing_plist_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let lc = Script::new(true, false);
    let probe = probe_job(&lc, &job, true);
    let lc = lc.prints(vec![ok("pid = 7")]);

    let steps = repair_with(&lc, &job, &probe, &no_install, RepairMode::Apply);

    assert!(steps.iter().all(RepairStep::changed), "{steps:?}");
    assert_eq!(
        std::fs::read_to_string(&job.plist).expect("read plist"),
        HAND_EDITED
    );
}

#[test]
fn a_missing_plist_is_installed_after_enable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), None);
    let lc = Script::new(true, false);
    let probe = probe_job(&lc, &job, true);
    let lc = lc.prints(vec![ok("pid = 7")]);
    lc.calls.borrow_mut().clear();
    let order = RefCell::new(Vec::new());
    let install = || {
        order.borrow_mut().push(lc.calls.borrow().len());
        Ok(())
    };

    let steps = repair_with(&lc, &job, &probe, &install, RepairMode::Apply);

    assert_eq!(lc.verbs(), vec!["enable", "print"]);
    assert_eq!(*order.borrow(), vec![1], "install runs after the enable");
    assert!(steps.iter().all(RepairStep::changed), "{steps:?}");
}

#[test]
fn a_failed_install_reports_its_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), None);
    let lc = Script::new(false, false);
    let probe = probe_job(&lc, &job, true);
    let install = || Err("`trusty-console service install` exited 1: boom".to_string());

    let steps = repair_with(&lc, &job, &probe, &install, RepairMode::Apply);

    assert!(
        matches!(&steps[0].status, StepStatus::Failed(w) if w.contains("boom")),
        "{steps:?}"
    );
}

/// #12849 idempotency: a second `--fix` on a healthy job changes nothing.
#[test]
fn a_healthy_job_takes_no_action() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let lc = Script::new(false, true);
    let probe = probe_job(&lc, &job, true);
    lc.calls.borrow_mut().clear();

    let steps = repair_with(&lc, &job, &probe, &no_install, RepairMode::Apply);

    assert!(steps.is_empty(), "{steps:?}");
    assert!(lc.verbs().is_empty(), "{:?}", lc.verbs());
}

#[test]
fn a_dry_run_runs_no_mutating_launchctl_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let job = job_in(dir.path(), Some(HAND_EDITED));
    let lc = Script::new(true, false);
    let probe = probe_job(&lc, &job, true);
    lc.calls.borrow_mut().clear();

    let steps = repair_with(&lc, &job, &probe, &no_install, RepairMode::DryRun);

    assert!(lc.verbs().is_empty(), "{:?}", lc.verbs());
    assert_eq!(steps.len(), 2, "{steps:?}");
    assert!(
        steps.iter().all(|s| s.status == StepStatus::Planned),
        "{steps:?}"
    );
}

#[test]
fn the_live_row_never_reads_launchd_in_a_test_build() {
    let home = tempfile::tempdir().expect("tempdir");
    let row = check_console_launchd(home.path());
    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
    assert!(row.message.contains("not applicable"), "{}", row.message);
    assert!(repair_console_launchd(home.path(), RepairMode::Apply).is_empty());
}

/// A runnable stand-in `trusty-console` in `dir`; returns its path.
fn stand_in_console(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(CONSOLE_BINARY);
    std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write stand-in binary");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make stand-in executable");
    path
}

/// The row for a job with no plist, given whether the binary was found.
fn row_without_plist(agents: &Path, found: Option<&PathBuf>) -> DoctorCheck {
    let job = job_in(agents, None);
    build_check(
        &job,
        &probe_job(&Script::new(false, false), &job, found.is_some()),
    )
}

/// #12849 regression: `cargo install` puts the console in the cargo bin
/// directory, which a launchd-started `tm` does not have on `PATH`.
#[test]
fn a_console_binary_only_in_the_cargo_bin_dir_is_found() {
    let cargo_bin = tempfile::tempdir().expect("tempdir");
    let path_dir = tempfile::tempdir().expect("tempdir");
    let cwd = tempfile::tempdir().expect("tempdir");
    let agents = tempfile::tempdir().expect("tempdir");
    let installed = stand_in_console(cargo_bin.path());
    let path_without_cargo_bin = path_dir.path().as_os_str();

    let found = locate_console_binary(
        Some(path_without_cargo_bin),
        cwd.path(),
        Some(cargo_bin.path()),
    );
    assert_eq!(found.as_ref(), Some(&installed));

    // The same binary reached through PATH gives the same row.
    let on_path = locate_console_binary(Some(cargo_bin.path().as_os_str()), cwd.path(), None);
    assert_eq!(on_path.as_ref(), Some(&installed));
    let via_cargo_bin = row_without_plist(agents.path(), found.as_ref());
    let via_path = row_without_plist(agents.path(), on_path.as_ref());
    assert_eq!(
        via_cargo_bin.status,
        CheckStatus::Warn,
        "{}",
        via_cargo_bin.message
    );
    assert_eq!(via_cargo_bin.status, via_path.status);
    assert_eq!(via_cargo_bin.message, via_path.message);

    // A copy on PATH still wins over the cargo bin directory.
    let first_on_path = stand_in_console(path_dir.path());
    let both = locate_console_binary(
        Some(path_without_cargo_bin),
        cwd.path(),
        Some(cargo_bin.path()),
    );
    assert_eq!(both, Some(first_on_path));
}

/// #12849: a binary in neither place is reported as not installed, naming
/// both places searched.
#[test]
fn a_console_binary_in_neither_place_is_reported_not_installed() {
    let cargo_bin = tempfile::tempdir().expect("tempdir");
    let path_dir = tempfile::tempdir().expect("tempdir");
    let cwd = tempfile::tempdir().expect("tempdir");
    let agents = tempfile::tempdir().expect("tempdir");

    let found = locate_console_binary(
        Some(path_dir.path().as_os_str()),
        cwd.path(),
        Some(cargo_bin.path()),
    );
    assert_eq!(found, None);
    let row = row_without_plist(agents.path(), found.as_ref());
    assert!(
        row.message
            .contains("not installed (not on PATH or in the cargo bin directory)"),
        "{}",
        row.message
    );
}
