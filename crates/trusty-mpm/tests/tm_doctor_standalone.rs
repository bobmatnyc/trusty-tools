//! `tm doctor` is a standalone diagnostic that needs no daemon (#6336).
//!
//! Why: doctor used to fetch the whole report from `GET /api/v1/doctor`, so
//! with no daemon running it printed `doctor failed: daemon unreachable: …`
//! and ran none of the 27 purely local checks — it refused to diagnose at
//! exactly the moment an operator needs a diagnosis. The unit tests around the
//! new row cannot catch a regression here, because the defect was never in a
//! function: it was in which function the CLI called. Only the real binary,
//! run with no daemon to answer, proves the command completes.
//! What: runs the built `tm doctor` under a scratch HOME and cwd. #6288 step 1:
//! doctor probes the daemon's unix socket only, and the scratch HOME's data
//! directory holds none, so the dial is refused at once. It then asserts the
//! local checks printed, that daemon reachability is ONE row saying "not
//! running", and that no output names a port. #10565 AC4: the line after the
//! header names the project the report checked, for a cwd run, `--dir`, and
//! `--fix --dry-run`.
//! Test: `cargo test -p trusty-mpm --test integration tm_doctor_standalone::`.

use crate::common;
use trusty_common::install_paths::TOOLS_DIR_NAME;

/// Run `tm doctor` with no daemon socket to dial.
///
/// The scratch HOME keeps the run off the operator's real framework root and
/// off their daemon socket — `common::tm_command_in` applies it along with the
/// rest of the #7568 scrub, which clears `TRUSTY_MPM_SOCKET` and the data-dir
/// overrides — so the socket path resolves under the scratch HOME, where
/// nothing is listening.
fn run_doctor_with_no_daemon() -> (bool, String, String) {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let output = common::tm_command_in(home.path())
        .arg("doctor")
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor`");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    (
        report_completed(&output.status, &stdout),
        stdout,
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The `overall:` line of a report whose verdict is FAIL.
const FAIL_VERDICT: &str = "\noverall: \u{274c} ";

/// Whether a `tm doctor` run printed a whole report and exited on its verdict.
///
/// Why (#12475): a FAIL row now exits 1, and a scratch HOME fails by design
/// (no content, no daemon), so "exited 0" no longer means "the report ran".
/// What: true when the exit code matches the `overall:` verdict — 1 for a
/// FAIL verdict, 0 for any other — and the verdict line printed at all.
/// Test: used by every daemonless `tm doctor` run in this target.
pub(crate) fn report_completed(status: &std::process::ExitStatus, stdout: &str) -> bool {
    let expected = if stdout.contains(FAIL_VERDICT) { 1 } else { 0 };
    stdout.contains("\noverall: ") && status.code() == Some(expected)
}

/// With no daemon reachable, doctor still reports every local check and says
/// so in one daemon row — it does not abort.
///
/// This is the regression the whole change exists to prevent. Before #6336 the
/// same invocation printed `doctor failed: daemon unreachable: …` and nothing
/// else, so every assertion below fails on the pre-fix binary.
#[test]
fn tm_doctor_reports_every_local_check_with_no_daemon() {
    let (ok, stdout, stderr) = run_doctor_with_no_daemon();

    assert!(
        ok,
        "`tm doctor` did not exit on its verdict.\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("doctor failed") && !stderr.contains("doctor failed"),
        "doctor aborted instead of reporting.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("daemon unreachable") && !stderr.contains("daemon unreachable"),
        "the pre-#6336 abort message is still emitted.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    assert!(
        stdout.contains("trusty-mpm doctor"),
        "no report header.\nstdout:\n{stdout}"
    );
    // A representative spread of the purely local battery: the instruction
    // pipeline, the deploy tiers, and a probe that shells out rather than
    // reading files. None of them needs a daemon, and none of them ran before.
    for check in [
        "instructions",
        "agents",
        "skills",
        "output_style",
        "deployment",
        "binary_provenance",
        "session_store",
    ] {
        assert!(
            stdout.contains(check),
            "local check {check:?} missing from the report.\nstdout:\n{stdout}"
        );
    }
    assert!(
        stdout.contains("overall:"),
        "no overall verdict.\nstdout:\n{stdout}"
    );
}

/// Daemon reachability is exactly ONE row, and with nothing listening it reads
/// "not running" — never an error, never a repeated complaint.
#[test]
fn tm_doctor_reports_the_absent_daemon_as_exactly_one_row() {
    let (ok, stdout, stderr) = run_doctor_with_no_daemon();
    assert!(
        ok,
        "`tm doctor` did not exit on its verdict.\nstderr:\n{stderr}"
    );

    let rows: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("trusty-mpm daemon:"))
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "expected exactly one daemon row, got {}.\nstdout:\n{stdout}",
        rows.len()
    );
    assert!(
        rows[0].contains("not running"),
        "daemon row does not say the daemon is not running: {}",
        rows[0]
    );

    // #2332 staleness and #4230 orphan detection are comparisons ABOUT a
    // daemon's answer. With no answer there is nothing to compare, so they are
    // skipped rather than restating the row above in worse words.
    for skipped in ["daemon_version", "daemon_orphan"] {
        assert!(
            !stdout.contains(skipped),
            "{skipped} reported without a daemon to reason about.\nstdout:\n{stdout}"
        );
    }
}

/// No line of doctor's output names a port.
///
/// The reported symptom was the literal string "port 7880 unreachable". The
/// row must survive #6288 moving the daemon to a Unix socket without being
/// reworded, which it can only do if it never names the transport.
#[test]
fn tm_doctor_output_never_names_a_daemon_port() {
    let (ok, stdout, stderr) = run_doctor_with_no_daemon();
    assert!(
        ok,
        "`tm doctor` did not exit on its verdict.\nstderr:\n{stderr}"
    );
    // #8926: the `tcp_listeners` row reports live TCP listeners by port on
    // purpose; on a host still running a pre-#6288-S3a daemon it names 7880.
    assert!(
        !stdout
            .lines()
            .filter(|line| !line.contains("tcp_listeners"))
            .any(|line| line.contains("7880")),
        "doctor output names port 7880.\nstdout:\n{stdout}"
    );
}

/// #7757: `--dir` points the project-scoped rows at another project.
///
/// The cwd is a scratch directory that is NOT the target, so the target's path
/// in the `session_scope` row can only come from `--dir`. Before the flag the
/// arg was rejected outright.
#[test]
fn tm_doctor_dir_scopes_the_session_scope_row_to_that_project() {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let target = tempfile::tempdir().expect("scratch target");
    let canonical = target.path().canonicalize().expect("canonical target");
    let output = common::tm_command_in(home.path())
        .args(["doctor", "--dir"])
        .arg(target.path())
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor --dir`");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        report_completed(&output.status, &stdout),
        "stderr:\n{stderr}"
    );
    let row = stdout
        .lines()
        .find(|l| l.contains("session_scope"))
        .unwrap_or_else(|| panic!("no session_scope row.\nstdout:\n{stdout}"));
    assert!(
        row.contains(&canonical.display().to_string()),
        "row is not scoped to --dir: {row}"
    );
}

/// #7757: a nonexistent `--dir` fails closed: non-zero, an error naming the
/// path, and no report on the cwd in its place.
#[test]
fn tm_doctor_dir_that_does_not_exist_fails_closed() {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let missing = cwd.path().join("absent-project");
    let output = common::tm_command_in(home.path())
        .args(["doctor", "--dir"])
        .arg(&missing)
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor --dir`");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "exited 0.\nstdout:\n{stdout}");
    assert!(
        stderr.contains("--dir") && stderr.contains("absent-project"),
        "error does not name the bad path.\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("session_scope"),
        "a report was printed anyway.\nstdout:\n{stdout}"
    );
}

/// #10212: a `--rotate-deps` FAIL row exits non-zero, so a script sees it.
///
/// A regular file where the shared `cargo-target/` dir belongs cannot be
/// listed, which the pass reports as one FAIL row, even in a dry run.
#[test]
fn tm_doctor_rotate_deps_fail_row_exits_non_zero() {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let tools = home.path().join(TOOLS_DIR_NAME);
    std::fs::create_dir_all(&tools).expect("tools dir");
    std::fs::write(tools.join("cargo-target"), b"not a dir").expect("file");
    let output = common::tm_command_in(home.path())
        .args(["doctor", "--rotate-deps"])
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor --rotate-deps`");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("  FAIL "),
        "no FAIL row.\nstdout:\n{stdout}"
    );
    assert!(
        !output.status.success(),
        "exited 0 despite a FAIL row.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// #10565 AC4: the line after the header names the project the report checked.
///
/// Returns that line, or panics with the whole stdout when the report is too
/// short to carry one.
fn project_header_line(stdout: &str) -> &str {
    let mut lines = stdout.lines();
    assert_eq!(
        lines.next(),
        Some("trusty-mpm doctor"),
        "no report header.\nstdout:\n{stdout}"
    );
    lines
        .next()
        .unwrap_or_else(|| panic!("report ends after its header.\nstdout:\n{stdout}"))
}

/// #10565 AC4: with no `--dir`, doctor names the cwd it scoped the report to.
///
/// The issue's case: run from a directory with no project settings, the
/// `deployment` row fails and nothing said which directory was checked, so the
/// failure read as a broken install. The scratch cwd here has no `.claude/`.
#[test]
fn tm_doctor_names_the_cwd_project_it_checked() {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let canonical = cwd.path().canonicalize().expect("canonical cwd");
    let output = common::tm_command_in(home.path())
        .arg("doctor")
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor`");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        report_completed(&output.status, &stdout),
        "stderr:\n{stderr}"
    );

    let line = project_header_line(&stdout);
    assert!(
        line.starts_with("project: ") && line.contains(&canonical.display().to_string()),
        "line after the header does not name the cwd {}: {line:?}",
        canonical.display()
    );
}

/// #10565 AC4: with `--dir`, the header names the target, never the cwd.
#[test]
fn tm_doctor_dir_names_the_target_project_not_the_cwd() {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let target = tempfile::tempdir().expect("scratch target");
    let canonical = target.path().canonicalize().expect("canonical target");
    let cwd_canonical = cwd.path().canonicalize().expect("canonical cwd");
    let output = common::tm_command_in(home.path())
        .args(["doctor", "--dir"])
        .arg(target.path())
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor --dir`");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        report_completed(&output.status, &stdout),
        "stderr:\n{stderr}"
    );

    let line = project_header_line(&stdout);
    assert!(
        line.starts_with("project: ") && line.contains(&canonical.display().to_string()),
        "line after the header does not name --dir {}: {line:?}",
        canonical.display()
    );
    assert!(
        !line.contains(&cwd_canonical.display().to_string()),
        "header names the cwd instead of --dir: {line:?}"
    );
}

/// #13141: the report names a plan runner that launchd holds but that is not
/// running.
///
/// The scratch HOME holds one assistant and the job's plist, and a fake
/// `launchctl` first on `PATH` answers for it. Off macOS the row prints as not
/// applicable.
#[test]
fn tm_doctor_reports_a_stopped_plan_runner() {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let assistant = home.path().join("trusty-agents").join("demo");
    let agents = home.path().join("Library").join("LaunchAgents");
    let bin = home.path().join("fake-bin");
    for dir in [&assistant, &agents, &bin] {
        std::fs::create_dir_all(dir).expect("fixture directory");
    }
    std::fs::write(assistant.join("instructions.md"), "").expect("instructions");
    std::fs::write(agents.join("com.trusty.assistants.plan.plist"), "").expect("plist");
    let fake = bin.join("launchctl");
    let script = "#!/bin/sh\n\
                  case \"$1\" in\n\
                  print) printf 'job = {\\n\\tstate = not running\\n\\tlast exit code = 1\\n}\\n' ;;\n\
                  print-disabled) printf 'disabled services = {\\n}\\n' ;;\n\
                  esac\n";
    trusty_common::exec_stub::write_executable(&fake, script).expect("write fake launchctl");
    // The first exec of a new script can stall for seconds on macOS (#12689).
    let warmed = std::process::Command::new(&fake).status();
    assert!(warmed.expect("warm the fake").success());

    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = common::tm_command_in(home.path())
        .env("PATH", path)
        .env("TRUSTY_MPM_LAUNCH_AGENTS_DIR", &agents)
        .env_remove("TA_ASSISTANTS_DIR")
        .env_remove("TAGENT_ASSISTANTS_DIR")
        .arg("doctor")
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor`");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let rows: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains(" plan_runner "))
        .collect();
    assert_eq!(rows.len(), 1, "stdout:\n{stdout}");
    let expected = if cfg!(target_os = "macos") {
        "but not running (state: not running, last exit code 1); due plans do not start — \
         `ta plan install-agent --load --restart` restarts it"
    } else {
        "not applicable on this platform"
    };
    assert!(rows[0].contains(expected), "{}", rows[0]);
}

/// #12475: a report with a FAIL row exits non-zero.
///
/// A scratch HOME with no installed content and no daemon fails by design
/// (`docs/plans/tm-release-regression-gate.md`), so the run is checked to
/// carry a FAIL verdict before its exit status is asserted. Before the fix
/// the same run printed `overall: ❌` and exited 0.
#[test]
fn tm_doctor_exits_non_zero_when_a_check_fails() {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let output = common::tm_command_in(home.path())
        .arg("doctor")
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor`");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains(FAIL_VERDICT) && stdout.lines().any(|l| l.starts_with("  \u{274c} ")),
        "the scratch HOME produced no FAIL row, so this run proves nothing.\nstdout:\n{stdout}"
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a FAIL verdict must exit 1.\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("one or more doctor checks failed"),
        "no error line names the failure.\nstderr:\n{stderr}"
    );
}

/// #10565 AC4: `--fix` names the project it is about to repair.
///
/// The Architect-directory incident was a `--fix` run; the operator could not
/// tell from the output which project's settings the repair targeted.
/// `--dry-run` writes nothing, and the scratch HOME keeps the walk off the
/// operator's own files.
#[test]
fn tm_doctor_fix_dry_run_names_the_project_it_checked() {
    let home = tempfile::tempdir().expect("scratch home");
    let cwd = tempfile::tempdir().expect("scratch cwd");
    let canonical = cwd.path().canonicalize().expect("canonical cwd");
    let output = common::tm_command_in(home.path())
        .args(["doctor", "--fix", "--dry-run"])
        .current_dir(cwd.path())
        .output()
        .expect("failed to spawn `tm doctor --fix --dry-run`");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr:\n{stderr}");

    let line = project_header_line(&stdout);
    assert!(
        line.starts_with("project: ") && line.contains(&canonical.display().to_string()),
        "line after the header does not name the cwd {}: {line:?}",
        canonical.display()
    );
}
