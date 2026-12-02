//! Tests for the Architect setup step (#12443). [`FakeRunner`] stands in for
//! the subprocess, so no test runs `tm`, launches a session or touches HOME.

use super::*;
use crate::commands::content_step::tests::{placed_with_mpm, FakeRunner};
use crate::commands::content_step::RunOutput;

/// The project directory the fake `tm fleet init` reports.
const PROJECT: &str = "/home/op/trusty-mpm-projects/architect";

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

/// `tm fleet init --no-launch` on a fresh home.
fn fresh_init() -> String {
    format!(
        "  done       created project directory {PROJECT}\n  done       git init in {PROJECT}\n  \
         skipped    launch (--no-launch)\nArchitect set up. Check it with `tm fleet status`.\n"
    )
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
    )
    .expect("the step ran");
    let install = &out.lines[0].line;
    assert!(install.starts_with(LINE_PREFIX), "{install}");
    assert!(install.contains("hooks"), "{install}");
    assert!(install.contains("MCP server entries"), "{install}");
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
    let first = run_if_mpm_placed(&placed, Some(&content_ok()), &fake, true).expect("ran");
    let second = run_if_mpm_placed(&placed, Some(&content_ok()), &fake, true).expect("ran");
    assert_eq!(first, second);
    assert!(first.ok);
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
    assert_eq!(run_if_mpm_placed(&placed, None, &fake, true), None);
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
    let out = run_if_mpm_placed(&placed_with_mpm(dir.path()), Some(&failed), &fake, true)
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
