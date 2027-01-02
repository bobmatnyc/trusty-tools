//! Tests for the Architect setup step (#12443). [`FakeRunner`] stands in for
//! the subprocess, so no test runs `tm`, launches a session or touches HOME.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
use crate::commands::content_step::RunOutput;

/// The project directory the fake `tm fleet init` reports.
const PROJECT: &str = "/home/user/trusty-mpm-projects/architect";

fn ok(stdout: &str) -> std::io::Result<RunOutput> {
    Ok(RunOutput {
        success: true,
        code: Some(0),
        stdout: stdout.to_owned(),
        stderr: String::new(),
    })
}

fn exit1(stderr: &str) -> std::io::Result<RunOutput> {
    Ok(RunOutput {
        success: false,
        code: Some(1),
        stdout: String::new(),
        stderr: stderr.to_owned(),
    })
}

/// The auto-setup rows `tm fleet init` prints after its steps when the browser
/// is already present (`auto_setup::run_and_print`, `report_lines`). A present
/// browser is not signed again, so no sign line follows.
const AUTO_SETUP_PRESENT: &str = "Setting up trusty-browser and trusty-computer MCP servers\n  \
     trusty-browser-mcp: installed; already registered\n  trusty-browser-mcp: needs the Connect \
     (approve the trusty-browser extension connection) grant\n  trusty-computer-mcp: skipped: \
     optional, not published to crates.io; build it from a trusty-tools source checkout, then \
     run `tm install` to register it; not registered (binary missing)\n";

/// The steps `tm fleet init --no-launch` prints on a fresh home.
fn fresh_init_steps() -> String {
    format!(
        "  done       created project directory {PROJECT}\n  done       git init in {PROJECT}\n  \
         skipped    launch (--no-launch)\nArchitect set up. Check it with `tm fleet status`.\n"
    )
}

/// `tm fleet init --no-launch` on a fresh home where `tm install` left the
/// browser in place: its steps, then its auto-setup rows.
fn fresh_init() -> String {
    format!("{}{AUTO_SETUP_PRESENT}", fresh_init_steps())
}

/// `tm fleet init --no-launch` run a second time.
fn rerun_init() -> String {
    format!(
        "  unchanged  project directory {PROJECT}\n  skipped    launch (--no-launch)\n\
         Nothing changed: the Architect is already set up.\n"
    )
}

/// A runner answering `tm install` with `install` and `tm fleet init` with `init`.
fn runner(
    install: fn() -> std::io::Result<RunOutput>,
    init: fn() -> std::io::Result<RunOutput>,
) -> FakeRunner {
    FakeRunner::by_program(move |_, args| match args.first() {
        Some(&"install") => install(),
        Some(&"fleet") => init(),
        other => panic!("unexpected tm call: {other:?}"),
    })
}

fn installed() -> std::io::Result<RunOutput> {
    ok("Framework installed. Run `trusty-mpm daemon` to start.\n")
}

fn content_ok() -> ContentStepOutcome {
    ContentStepOutcome {
        ok: true,
        command: "tm content update".to_owned(),
        detail: "pinned content-v0.3.0".to_owned(),
    }
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|a| (*a).to_owned()).collect()
}

/// #12443 AC2: the placed `tm install`, then `tm fleet init --no-launch`, and
/// never a call that could launch a session.
#[test]
fn setup_runs_tm_install_then_fleet_init_without_launching() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = runner(installed, || ok(&fresh_init()));
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        true,
        true,
    )
    .expect("the step ran");
    let tm = dir.path().join("tm");
    assert_eq!(
        fake.calls(),
        vec![
            (tm.clone(), args(&["install"])),
            (tm, args(&["fleet", "init", "--no-launch"])),
        ]
    );
    assert!(out.ok, "{out:?}");
    assert_eq!(out.retry, None);
    assert_eq!(out.lines.len(), 2, "one line per command: {out:?}");
    assert!(out.lines.iter().all(|l| l.status == SetupStatus::Done));
}

/// #12443 AC2: each line names what its command wrote.
#[test]
fn report_lines_name_what_each_command_wrote() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = runner(installed, || ok(&fresh_init()));
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        true,
        true,
    )
    .expect("the step ran");
    let install = &out.lines[0].line;
    assert!(install.starts_with(LINE_PREFIX), "{install}");
    assert!(install.contains("hooks"), "{install}");
    // #14847: `tm install` registers no MCP server of its own accord.
    assert!(!install.contains("MCP"), "{install}");
    let init = &out.lines[1].line;
    assert!(init.contains(PROJECT), "{init}");
    assert!(init.contains("not launched"), "{init}");
}

/// #12443 AC3: a failed `tm install` stops the step, keeps the binaries, and
/// names the one retry command.
#[test]
fn a_failed_tm_install_stops_and_names_the_retry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = runner(
        || exit1("Error: install incomplete: the Claude Code hooks were not wired\n"),
        || panic!("fleet init must not run after a failed tm install"),
    );
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        true,
        true,
    )
    .expect("the step ran");
    assert_eq!(fake.calls().len(), 1, "only tm install ran");
    assert!(!out.ok);
    assert_eq!(out.retry.as_deref(), Some(RETRY_FROM_INSTALL));
    assert_eq!(out.lines.len(), 1);
    let line = &out.lines[0];
    assert_eq!(line.status, SetupStatus::Failed);
    assert!(line.line.contains("hooks were not wired"), "{line:?}");
    assert!(line.line.contains("binaries are installed"), "{line:?}");
    assert!(line.line.contains(RETRY_FROM_INSTALL), "{line:?}");
}

/// #12443 AC3: a failed `tm fleet init` names its own retry command.
#[test]
fn a_failed_fleet_init_names_its_retry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = runner(installed, || {
        exit1("Error: tm fleet init writes nothing without its seed files\n")
    });
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        true,
        true,
    )
    .expect("the step ran");
    assert!(!out.ok);
    assert_eq!(out.retry.as_deref(), Some(RETRY_FROM_FLEET));
    assert_eq!(out.lines[1].status, SetupStatus::Failed);
    assert!(out.lines[1].line.contains("seed files"), "{out:?}");
    assert!(out.lines[1].line.contains(RETRY_FROM_FLEET), "{out:?}");
}

/// #12443: a `tm` that cannot start is a failed outcome naming the retry.
#[test]
fn a_tm_that_cannot_start_is_a_failed_setup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = FakeRunner::answering(|| Err(std::io::Error::other("exec format error")));
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        true,
        true,
    )
    .expect("the step ran");
    assert!(!out.ok);
    assert!(out.lines[0].line.contains("exec format error"), "{out:?}");
    assert_eq!(out.retry.as_deref(), Some(RETRY_FROM_INSTALL));
}

/// #12443: an Architect recorded elsewhere is a WARN; the install stays ok.
#[test]
fn an_existing_architect_is_a_warn_not_a_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = runner(installed, || {
        exit1(
            "Error: an Architect is already set up at /srv/arch; there is one per user. Run \
             `tm fleet status --dir /srv/arch`, or remove that entry from `[supervisor] projects` \
             first\n",
        )
    });
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        true,
        true,
    )
    .expect("the step ran");
    assert!(out.ok, "{out:?}");
    assert_eq!(out.retry, None);
    let line = &out.lines[1];
    assert_eq!(line.status, SetupStatus::Warn);
    assert!(line.line.contains("WARN"), "{line:?}");
    assert!(line.line.contains("/srv/arch"), "{line:?}");
}

/// #12443: a re-run reports unchanged, and gives the same outcome twice.
#[test]
fn a_rerun_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let placed = placed_with_mpm(dir.path());
    let fake = runner(installed, || ok(&rerun_init()));
    let first = run_if_mpm_placed(&placed, Some(&content_ok()), &fake, true, true).expect("ran");
    let second = run_if_mpm_placed(&placed, Some(&content_ok()), &fake, true, true).expect("ran");
    assert_eq!(first, second);
    assert!(first.ok);
    // #12443 critic LOW: a re-run of `tm install` may change nothing.
    let install = &first.lines[0].line;
    assert!(install.contains("set up (or confirmed)"), "{install}");
    assert!(!install.contains("wrote"), "{install}");
    let line = &first.lines[1];
    assert_eq!(line.status, SetupStatus::Unchanged);
    assert!(line.line.contains("changed nothing"), "{line:?}");
    assert!(line.line.contains(PROJECT), "{line:?}");
}

/// #12443: the content step's gate. Without trusty-mpm placed nothing runs.
#[test]
fn no_setup_without_trusty_mpm() {
    let fake = runner(installed, || ok(&fresh_init()));
    let placed = vec![(
        "trusty-search".to_owned(),
        PathBuf::from("/x/trusty-search"),
    )];
    assert_eq!(run_if_mpm_placed(&placed, None, &fake, true, true), None);
    assert!(fake.calls().is_empty());
}

/// #12443: a failed content step runs no setup and names the full retry.
#[test]
fn a_failed_content_step_runs_no_setup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = runner(installed, || ok(&fresh_init()));
    let failed = ContentStepOutcome {
        ok: false,
        ..content_ok()
    };
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&failed),
        &fake,
        true,
        true,
    )
    .expect("the step reported");
    assert!(fake.calls().is_empty());
    assert!(!out.ok);
    assert_eq!(out.retry.as_deref(), Some(RETRY_FROM_CONTENT));
    assert_eq!(out.lines[0].status, SetupStatus::NotRun);
}

/// #12443: `--dry-run` names both commands, with `--no-launch`, and only when
/// trusty-mpm is selected.
#[test]
fn dry_run_names_both_commands_and_runs_nothing() {
    let dir = Path::new("/opt/bin");
    let cmd = dry_run_command(["trusty-search", MPM_CRATE].into_iter(), dir).expect("named");
    assert_eq!(
        cmd,
        "/opt/bin/tm install && /opt/bin/tm fleet init --no-launch"
    );
    assert_eq!(dry_run_command(["trusty-search"].into_iter(), dir), None);
}

/// #12443 critic MEDIUM: two recorded Architects is tm's broken-config refusal
/// (`resolve_dir`), so the setup fails and names the retry; never the WARN.
#[test]
fn two_recorded_architects_is_a_failure_not_a_warn() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = runner(installed, || {
        exit1(
            "Error: /home/user/.trusty-mpm/config.toml records more than one Architect in \
             `[supervisor] projects` (/a, /b); pass --dir\n",
        )
    });
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        true,
        true,
    )
    .expect("the step ran");
    assert!(!out.ok, "{out:?}");
    assert_eq!(out.retry.as_deref(), Some(RETRY_FROM_FLEET));
    let line = &out.lines[1];
    assert_eq!(line.status, SetupStatus::Failed, "{line:?}");
    assert!(line.line.contains("pass --dir"), "{line:?}");
    assert!(line.line.contains(RETRY_FROM_FLEET), "{line:?}");
}

/// #12443 ruling 03:43Z: `--no-service` / `TCTL_NO_SERVICE_BOOTSTRAP` skips the
/// step, runs no `tm`, and names the one command to run it later.
#[test]
fn no_service_skips_the_setup_and_names_the_later_command() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fake = runner(
        || panic!("tm install must not run under --no-service"),
        || panic!("tm fleet init must not run under --no-service"),
    );
    let out = run_if_mpm_placed(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        false,
        true,
    )
    .expect("the step reported");
    assert!(fake.calls().is_empty());
    assert!(out.ok, "a skip is not a failure: {out:?}");
    assert_eq!(out.retry, None);
    assert_eq!(out.lines.len(), 1, "{out:?}");
    let line = &out.lines[0];
    assert_eq!(line.status, SetupStatus::Skipped);
    assert!(line.line.contains("skipped"), "{line:?}");
    assert!(line.line.contains("--no-service"), "{line:?}");
    assert!(line.line.contains(RETRY_FROM_INSTALL), "{line:?}");
}

/// Runs the step on a fresh home, logging each `tm` call and each narrated line
/// into one list, in the order they happen.
fn ordered_log(
    install: fn() -> std::io::Result<RunOutput>,
    init: fn() -> std::io::Result<RunOutput>,
) -> (ArchitectSetupOutcome, Vec<String>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = Rc::new(RefCell::new(Vec::new()));
    let calls = Rc::clone(&log);
    let fake = FakeRunner::by_program(move |_, args| {
        calls.borrow_mut().push(format!("RUN {}", args.join(" ")));
        match args.first() {
            Some(&"install") => install(),
            _ => init(),
        }
    });
    let mut emit = |level: Level, line: &str| log.borrow_mut().push(format!("{level:?} {line}"));
    let out = run_step(
        &placed_with_mpm(dir.path()),
        Some(&content_ok()),
        &fake,
        true,
        &mut emit,
    )
    .expect("the step ran");
    let lines = log.borrow().clone();
    (out, lines)
}

/// #12443 ruling 03:43Z: each command is announced before it starts. #14847:
/// the `tm install` notice promises no browser build, since #13504 ended it.
#[test]
fn each_command_is_announced_before_it_runs() {
    let (_, log) = ordered_log(installed, || ok(&fresh_init()));
    assert_eq!(log.len(), 6, "{log:#?}");
    assert!(
        log[0].starts_with("Info architect setup: starting"),
        "{log:#?}"
    );
    assert!(log[0].contains("tm install`"), "{log:#?}");
    assert!(!log[0].contains("trusty-browser"), "{log:#?}");
    assert_eq!(log[1], "RUN install");
    assert!(log[2].contains("set up (or confirmed)"), "{log:#?}");
    assert!(
        log[3].starts_with("Info architect setup: starting"),
        "{log:#?}"
    );
    assert!(log[3].contains("fleet init --no-launch`"), "{log:#?}");
    assert_eq!(log[4], "RUN fleet init --no-launch");
    assert!(log[5].contains("not launched"), "{log:#?}");
}

/// What `tm install` prints when `cargo install trusty-browser` failed; it
/// still exits 0 (`auto_setup::run_and_print`).
fn install_browser_unbuilt() -> std::io::Result<RunOutput> {
    ok(
        "Setting up trusty-browser and trusty-computer MCP servers\n  installing \
        trusty-browser-mcp (cargo install trusty-browser --locked)\n  trusty-browser-mcp: \
        skipped: `cargo install trusty-browser` failed (exit status: 101); not registered \
        (binary missing)\n  trusty-computer-mcp: skipped: optional, not published to \
        crates.io; not registered (binary missing)\nFramework installed. Run `trusty-mpm \
        daemon` to start.\n",
    )
}

/// #12443 ruling 03:43Z: a failed trusty-browser build inside an exit-0
/// `tm install` does not stop fleet init. Ruling 05:00Z: fleet init did not
/// rebuild it, so the failure names its retry and fails the step.
#[test]
fn a_browser_build_failure_fails_the_step_and_the_architect_is_still_set_up() {
    let (out, log) = ordered_log(install_browser_unbuilt, || ok(&fresh_init()));
    assert!(!out.ok, "{out:?}");
    assert_eq!(out.retry.as_deref(), Some(RETRY_BROWSER_BUILD));
    assert!(
        log.iter().any(|l| l == "RUN fleet init --no-launch"),
        "{log:#?}"
    );
    assert_eq!(out.lines.len(), 3, "{out:?}");
    assert_eq!(out.lines[0].status, SetupStatus::Done);
    assert_eq!(out.lines[1].status, SetupStatus::Done);
    let browser = &out.lines[2];
    assert_eq!(browser.status, SetupStatus::Failed, "{browser:?}");
    assert!(browser.line.contains("trusty-browser"), "{browser:?}");
    assert!(browser.line.contains("exit status: 101"), "{browser:?}");
    assert!(
        browser.line.contains(&format!("`{RETRY_BROWSER_BUILD}`")),
        "{browser:?}"
    );
}

/// What `tm install` prints when it built trusty-browser but could not sign
/// it; it exits non-zero (`auto_setup::run_with`).
fn install_browser_unsigned() -> std::io::Result<RunOutput> {
    Ok(RunOutput {
        success: false,
        code: Some(1),
        stdout: "  trusty-browser-mcp: installed now; registered\n  trusty-browser: NOT \
                 signed: `tctl sign trusty-browser` failed (exit status: 1); then run \
                 `tctl sign trusty-browser`\n"
            .to_owned(),
        stderr: "Error: install incomplete\n\nCaused by:\n    trusty-browser was \
                 installed but not signed; run `tctl sign trusty-browser`\n"
            .to_owned(),
    })
}

/// #12443 ruling 03:43Z: `tm install` exits non-zero when it built
/// trusty-browser but could not sign it. The rest of `tm install` ran, so
/// fleet init runs and both commands report done; the browser line names
/// `tctl sign`.
#[test]
fn a_browser_sign_failure_still_sets_up_the_architect() {
    let (out, log) = ordered_log(install_browser_unsigned, || ok(&fresh_init()));
    assert!(
        log.iter().any(|l| l == "RUN fleet init --no-launch"),
        "{log:#?}"
    );
    assert_eq!(out.lines[0].status, SetupStatus::Done, "{out:?}");
    assert_eq!(out.lines[1].status, SetupStatus::Done, "{out:?}");
    let browser = &out.lines[2];
    assert!(
        browser.line.contains(&format!("`{RETRY_BROWSER_SIGN}`")),
        "{browser:?}"
    );
}

/// `tm fleet init` whose own auto-setup built the browser and signed it.
fn init_rebuilt_browser() -> std::io::Result<RunOutput> {
    ok(&format!(
        "{}Setting up trusty-browser and trusty-computer MCP servers\n  trusty-browser-mcp: \
         installed now; registered\n  trusty-browser: signed with Developer ID and attested \
         (tctl sign)\n",
        fresh_init_steps()
    ))
}

/// #12443: the unpublished trusty-computer skip is not a browser failure, and
/// a browser that fleet init's own auto-setup rebuilt and signed clears an
/// earlier build or sign failure (ruling 05:00Z).
#[test]
fn no_browser_warn_when_the_browser_ended_up_set_up() {
    let (out, _) = ordered_log(
        || {
            ok(
                "  trusty-browser-mcp: installed; already registered\n  trusty-computer-mcp: \
                skipped: optional, not published to crates.io; not registered (binary missing)\n",
            )
        },
        || ok(&fresh_init()),
    );
    assert_eq!(out.lines.len(), 2, "{out:?}");
    for install in [install_browser_unbuilt, install_browser_unsigned] {
        let (out, _) = ordered_log(install, init_rebuilt_browser);
        assert!(out.ok, "fleet init's rebuild cleared it: {out:?}");
        assert_eq!(out.retry, None);
        assert_eq!(
            out.lines.len(),
            2,
            "fleet init's rebuild cleared it: {out:?}"
        );
    }
}

/// The auto-setup rows `tm install` and `tm fleet init` print on a host with
/// no cargo (`auto_setup`'s `Install::Missing`); both commands exit 0.
const NO_CARGO_ROWS: &str = "Setting up trusty-browser and trusty-computer MCP servers\n  \
     trusty-browser-mcp: skipped: no `cargo` on PATH; not registered (binary missing)\n  \
     trusty-computer-mcp: skipped: optional, not published to crates.io; not registered \
     (binary missing)\n";

fn install_no_cargo() -> std::io::Result<RunOutput> {
    ok(&format!(
        "{NO_CARGO_ROWS}Framework installed. Run `trusty-mpm daemon` to start.\n"
    ))
}

fn init_no_cargo() -> std::io::Result<RunOutput> {
    ok(&format!("{}{NO_CARGO_ROWS}", fresh_init_steps()))
}

/// Why (#12894): with no cargo on PATH the skipped browser part printed as
/// `error: architect setup: ...` and the install exited 2, while the
/// summarizer's identical skip was info.
/// What: both commands report the no-cargo row; the step stays `ok` with no
/// retry, its browser line is `Skipped` and narrated as info, nothing is
/// narrated as an error, and the issue's backtick-less wording reads the same.
/// Test: This is the test.
#[test]
fn no_cargo_skips_the_browser_as_info_and_keeps_the_step_ok_12894() {
    let (out, log) = ordered_log(install_no_cargo, init_no_cargo);
    assert!(out.ok, "{out:?}");
    assert_eq!(out.retry, None);
    assert_eq!(out.lines.len(), 3, "{out:?}");
    let browser = &out.lines[2];
    assert_eq!(browser.status, SetupStatus::Skipped, "{browser:?}");
    assert!(browser.line.contains("no `cargo` on PATH"), "{browser:?}");
    let skipped = format!("Info {}", browser.line);
    assert!(log.contains(&skipped), "{log:#?}");
    assert!(!log.iter().any(|l| l.starts_with("Error ")), "{log:#?}");

    // #12894: the wording the issue quotes, without backticks.
    let plain = RunOutput {
        success: true,
        code: Some(0),
        stdout: "  trusty-browser-mcp: skipped: no cargo on PATH; not registered\n".to_owned(),
        stderr: String::new(),
    };
    assert!(matches!(browser_part(&plain), Browser::NoCargo(_)));
}

// #12894: from here to the end of the file the tests name only items that
// exist at 117c6eba5f, so appended there they compile and fail by assertion.

/// tm's browser row on a host with no cargo, in the wording the issue quotes.
const ISSUE_NO_CARGO_ROW: &str =
    "  trusty-browser-mcp: skipped: no cargo on PATH; not registered (binary missing)\n";

/// `tm fleet init --no-launch` on a host with no cargo: its steps, then the row.
fn init_issue_no_cargo() -> std::io::Result<RunOutput> {
    ok(&format!("{}{ISSUE_NO_CARGO_ROW}", fresh_init_steps()))
}

/// Why (#12894): tm's no-cargo browser skip failed the step and printed as
/// `error: architect setup: ...`, so the install exited 2.
/// What: both commands print the issue's row and exit 0; the step is `ok`
/// with no retry, its browser line is `Skipped` and narrated at `Info`, and
/// nothing is narrated at `Error`.
/// Test: This is the test.
#[test]
fn the_issue_no_cargo_row_keeps_the_step_ok_and_prints_as_info_12894() {
    let (out, log) = ordered_log(
        || ok(&format!("{ISSUE_NO_CARGO_ROW}Framework installed.\n")),
        init_issue_no_cargo,
    );
    assert!(out.ok, "{out:?}");
    assert_eq!(out.retry, None, "{out:?}");
    assert_eq!(out.lines.len(), 3, "{out:?}");
    let browser = &out.lines[2];
    assert_eq!(browser.status, SetupStatus::Skipped, "{browser:?}");
    assert!(log.contains(&format!("Info {}", browser.line)), "{log:#?}");
    assert!(!log.iter().any(|l| l.starts_with("Error ")), "{log:#?}");
}

/// Why (#12894): the no-cargo skip ranks below every failure, so a real
/// browser build failure beside it still fails the step.
/// What: `tm install` reports a failed browser build and fleet init reports
/// the no-cargo row; the step is not `ok`, names the build retry, and its
/// browser line is the build failure.
/// Test: This is the test.
#[test]
fn a_real_browser_failure_beside_a_no_cargo_row_still_fails_the_step_12894() {
    let (out, log) = ordered_log(install_browser_unbuilt, init_issue_no_cargo);
    assert!(!out.ok, "{out:?}");
    assert_eq!(out.retry.as_deref(), Some(RETRY_BROWSER_BUILD));
    assert_eq!(out.lines.len(), 3, "{out:?}");
    let browser = &out.lines[2];
    assert_eq!(browser.status, SetupStatus::Failed, "{browser:?}");
    assert!(browser.line.contains("exit status: 101"), "{browser:?}");
    assert!(log.contains(&format!("Error {}", browser.line)), "{log:#?}");
}

// #13504: tm builds trusty-browser only under `tm install --install-mcp-servers`.
// These tests name only items that exist before the tctl fix, so they compile
// there and fail by assertion.

/// The opt-in flag tm names in its skip row (#13504).
const OPT_IN: &str = "tm install --install-mcp-servers";

/// #14847: tm's row for a present browser that nobody opted in to connect
/// (`auto_setup::report_lines`). Pinned by trusty-mpm's
/// `tctl_matches_the_browser_failure_text`.
const NOT_CONNECTED_ROW: &str = "  trusty-browser-mcp: installed; browser tools are not \
     connected; to connect them, run `tm install --install-mcp-servers`\n";

/// Why (#14847): tctl places trusty-browser and tm leaves it unregistered; that
/// is the default, so neither command may read as a failed browser part.
/// What: both commands print the row; the step is `ok` with no retry and no
/// browser line. An unreadable config from either command still fails it.
/// Test: This is the test.
#[test]
fn an_unconnected_browser_keeps_the_step_ok_14847() {
    let init = || ok(&format!("{}{NOT_CONNECTED_ROW}", fresh_init_steps()));
    let (out, log) = ordered_log(|| ok(NOT_CONNECTED_ROW), init);
    assert!(out.ok, "{out:?}");
    assert_eq!(out.retry, None, "{out:?}");
    assert_eq!(out.lines.len(), 2, "{out:?}");
    assert!(!log.iter().any(|l| l.starts_with("Error ")), "{log:#?}");

    let failed = || ok("  trusty-browser-mcp: installed; registration FAILED: not valid JSON\n");
    let (out, _) = ordered_log(failed, init);
    assert!(!out.ok, "{out:?}");
}

/// Why (#14847): tm reports a malformed config beside a skipped build; the skip
/// markers must not hide that failure.
/// What: a `registration FAILED` row with each skip marker fails the step.
/// Test: This is the test.
#[test]
fn a_failed_registration_is_never_read_as_a_skipped_build_14847() {
    for why in ["cargo install not run (it is opt-in)", "no `cargo` on PATH"] {
        let row =
            format!("  trusty-browser-mcp: skipped: {why}; registration FAILED: bad config\n");
        let out = ok(&row).expect("ran");
        assert_eq!(
            browser_part(&out),
            // #14991: reading the config failed, so the retry connects nothing.
            Browser::Failed(row.trim().to_owned(), RETRY_AFTER_CONFIG)
        );
    }
}

/// Why (#14991): the retry after a broken `.claude.json` was the opt-in
/// command. It repairs nothing, and it connects the browser once the file is fine.
/// What: each broken form, from either command, fails the step, names the file
/// and its repair, and names no command with the opt-in flag.
/// Test: This is the test.
#[test]
fn a_broken_config_is_named_and_its_retry_connects_nothing_14991() {
    for why in [
        "/home/user/.claude.json is not valid JSON: expected value at line 1 column 1",
        "`mcpServers` in /home/user/.claude.json is not a JSON object",
    ] {
        let row = format!("  trusty-browser-mcp: installed; registration FAILED: {why}\n");
        let (row_install, row_init) = (row.clone(), format!("{}{row}", fresh_init_steps()));
        let fake = FakeRunner::by_program(move |_, args| match args.first() {
            Some(&"install") => ok(&row_install),
            _ => ok(&row_init),
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let placed = placed_with_mpm(dir.path());
        let out = run_if_mpm_placed(&placed, Some(&content_ok()), &fake, true, true)
            .expect("the step ran");
        assert!(!out.ok, "{out:?}");
        assert_eq!(out.retry.as_deref(), Some("tm install"), "{out:?}");
        let line = &out.lines[2].line;
        assert_eq!(out.lines[2].status, SetupStatus::Failed, "{line}");
        assert!(
            line.contains("/home/user/.claude.json must be repaired"),
            "{line}"
        );
        assert!(line.contains("run `tm install`"), "{line}");
        assert!(!line.contains("--install-mcp-servers"), "{line}");
    }
}

/// What: the path is found in each wording of tm, also with a space in it; a
/// row without the file gives `None`.
/// Test: This is the test.
#[test]
fn the_broken_config_is_named_in_each_wording_14991() {
    let file = "/Volumes/My Disk/.claude.json";
    for why in [
        format!("{file} is not valid JSON: x"),
        format!("{file} is not a JSON object"),
        format!("`mcpServers` in {file} is not a JSON object"),
        format!("cannot read {file}: Permission denied"),
    ] {
        let row = format!("trusty-browser-mcp: installed; registration FAILED: {why}");
        assert_eq!(broken_config(&row), Some(file), "{row}");
    }
    assert_eq!(broken_config("registration FAILED: bad config"), None);
}

/// `tm install` with no flag: tm's opt-in skip row (`auto_setup::ensure_binary`).
fn install_opt_in_skip() -> std::io::Result<RunOutput> {
    ok(
        "  trusty-browser-mcp: skipped: cargo install not run (it is opt-in); \
        `tm install --install-mcp-servers` installs it; not registered (binary missing)\n\
        Framework installed.\n",
    )
}

/// `tm fleet init --no-launch`: its steps, then tm's `--no-launch` skip row.
fn init_opt_in_skip() -> std::io::Result<RunOutput> {
    ok(&format!(
        "{}  trusty-browser-mcp: skipped: cargo install not run (--no-launch builds \
         nothing); `tm install --install-mcp-servers` installs it; not registered (binary \
         missing)\n",
        fresh_init_steps()
    ))
}

/// Why (#13504): tm no longer builds trusty-browser unless asked, so a fresh
/// `tctl install` must not report that skip as a failed browser part.
/// What: both commands print tm's opt-in skip row; the step is `ok` with no
/// retry, its browser line is an optional `Skipped` info line naming
/// [`OPT_IN`], with no "install Rust" advice, and nothing is narrated as an error.
/// Test: This is the test.
#[test]
fn an_opt_in_browser_skip_keeps_the_step_ok_and_names_the_flag_13504() {
    let (out, log) = ordered_log(install_opt_in_skip, init_opt_in_skip);
    assert!(out.ok, "{out:?}");
    assert_eq!(out.retry, None, "{out:?}");
    assert_eq!(out.lines.len(), 3, "{out:?}");
    let browser = &out.lines[2];
    assert_eq!(browser.status, SetupStatus::Skipped, "{browser:?}");
    assert!(browser.line.contains("optional"), "{browser:?}");
    assert!(
        browser.line.contains(&format!("run `{OPT_IN}`")),
        "{browser:?}"
    );
    assert!(!browser.line.contains("install Rust"), "{browser:?}");
    assert!(log.contains(&format!("Info {}", browser.line)), "{log:#?}");
    assert!(!log.iter().any(|l| l.starts_with("Error ")), "{log:#?}");
}

/// Why (#13504): every browser retry tctl prints must name a command that
/// builds; a bare `tm install` no longer does.
/// What: the build retry is [`OPT_IN`]; the no-cargo skip names it; and a
/// real build failure (what an opted-in or older tm prints) still fails the
/// step with that retry, so the opt-in skip match swallows no failure.
/// Test: This is the test.
#[test]
fn browser_retries_name_the_opt_in_flag_and_a_build_failure_still_fails_13504() {
    assert_eq!(RETRY_BROWSER_BUILD, OPT_IN);
    let (out, _) = ordered_log(install_no_cargo, init_no_cargo);
    assert!(
        out.lines[2].line.contains(&format!("`{OPT_IN}`")),
        "{out:?}"
    );
    let (out, log) = ordered_log(install_browser_unbuilt, init_opt_in_skip);
    assert!(!out.ok, "{out:?}");
    assert_eq!(out.retry.as_deref(), Some(OPT_IN));
    let browser = &out.lines[2];
    assert_eq!(browser.status, SetupStatus::Failed, "{browser:?}");
    assert!(browser.line.contains("exit status: 101"), "{browser:?}");
    assert!(log.contains(&format!("Error {}", browser.line)), "{log:#?}");
}
