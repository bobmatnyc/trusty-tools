//! Tests for `browser_setup.rs` (#14979). No test runs the real
//! `trusty-browser`; each child is a fake script in a temp directory.

use std::cell::Cell;
use std::path::PathBuf;

use super::*;
use crate::commands::content_step::tests::FakeRunner;
use crate::commands::content_step::{ProcessRunner, RunOutput};
use crate::commands::test_support::write_exec_script;

const EXE: &str = "/bin/dir/trusty-browser";

/// A fake `trusty-browser` with `body`; it logs its arguments beside itself.
fn fake(dir: &Path, body: &str) -> PathBuf {
    let exe = dir.join("trusty-browser");
    let text = format!("#!/bin/sh\necho \"$@\" >> \"$0.log\"\n{body}\n");
    write_exec_script(&exe, &text);
    exe
}

fn answer(code: Option<i32>, stdout: &'static str, stderr: &'static str) -> Support {
    let runner = FakeRunner::by_program(move |exe, args| {
        assert_eq!(exe, Path::new(EXE));
        assert_eq!(args, SETUP_HELP_ARGS);
        Ok(RunOutput {
            success: code == Some(0),
            code,
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        })
    });
    support(Path::new(EXE), &runner)
}

/// Why: an error while finding out must not read as "this release has no
/// setup", and a stranger's exit 0 must not read as having it.
/// What: the usage text is `Yes`; clap's own refusal is `No`; another code,
/// another text, a signal and a failed start are `Unknown` with their cause.
/// Test: This is the test.
#[test]
fn only_a_clear_answer_counts_as_having_or_lacking_setup() {
    let usage = "Connect Chrome, step by step\n\nUsage: trusty-browser setup\n";
    assert_eq!(answer(Some(0), usage, ""), Support::Yes);
    let old = "error: unrecognized subcommand 'setup'\n\nUsage: trusty-browser <COMMAND>\n";
    assert_eq!(answer(Some(2), "", old), Support::No);

    for (code, stdout, stderr, cause) in [
        (Some(0), "hello\n", "", "hello"),
        (Some(1), "", "disk is full\n", "disk is full"),
        (Some(1), "", old, "code 1"),
        (Some(2), "", "error: bad value\n", "bad value"),
        (None, "", "", "a signal"),
    ] {
        match answer(code, stdout, stderr) {
            Support::Unknown(why) => assert!(why.contains(cause), "{why}"),
            other => panic!("{code:?} {stdout:?} {stderr:?} read as {other:?}"),
        }
    }
    let failing = FakeRunner::answering(|| Err(std::io::Error::other("killed at its deadline")));
    match support(Path::new(EXE), &failing) {
        Support::Unknown(why) => assert!(why.contains("killed at its deadline"), "{why}"),
        other => panic!("a failed start read as {other:?}"),
    }
}

/// Why: the steps after the broker need a person, and the MCP question is one
/// of them; tctl must not run into them without a terminal.
/// What: a fake `setup` prints the broker line and would write a file later; it
/// is ended first. A lone line is `Current`, a longer one `Started`. The only
/// arguments the fake ever saw are `setup --help` and `setup`.
/// Test: This is the test.
#[test]
fn the_broker_step_stops_setup_before_the_steps_of_a_person() {
    for (says, want) in [
        ("echo 'Broker: running on this build.'", BrokerRun::Current),
        (
            "echo 'Restarting the broker on the new build: x'\n\
             echo 'Broker: running on this build. It starts at login.'",
            BrokerRun::Started,
        ),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let body = format!(
            "if [ \"$2\" = --help ]; then echo 'Usage: trusty-browser setup'; exit 0; fi\n\
             {says}\ntrap '' PIPE\nsleep 3\ntouch \"$0.late\""
        );
        let exe = fake(dir.path(), &body);
        assert_eq!(support(&exe, &ProcessRunner::probe()), Support::Yes);
        assert_eq!(broker_step(&exe, Duration::from_secs(60)), Ok(want));
        std::thread::sleep(Duration::from_secs(4));
        assert!(!dir.path().join("trusty-browser.late").exists());
        let log = std::fs::read_to_string(dir.path().join("trusty-browser.log")).expect("log");
        assert_eq!(log, "setup --help\nsetup\n");
    }
}

/// Why: a foreign launchd job, or a broker that did not come back, must reach
/// the person with the words of `setup`.
/// What: an end without the broker line is `Err` with all of stderr, or with
/// the last output line, or says that there was none; also with exit code 0.
/// Test: This is the test.
#[test]
fn a_broker_step_without_the_line_is_an_error_with_its_cause() {
    for (body, cause) in [
        (
            "echo 'Setup is not finished. A different launchd job owns com.trusty.browser \
             (/opt/x.plist)' >&2\nexit 1",
            "A different launchd job owns com.trusty.browser (/opt/x.plist)",
        ),
        (
            "echo 'Restarting the broker'\nexit 0",
            "Restarting the broker",
        ),
        ("exit 0", "without a word"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = fake(dir.path(), body);
        let why = broker_step(&exe, Duration::from_secs(60)).expect_err("no broker line");
        assert!(why.contains(cause), "{why}");
    }
    let gone = broker_step(Path::new("/nonexistent/trusty-browser"), BROKER_DEADLINE);
    assert!(gone.expect_err("no program").contains("could not run it"));
}

/// What: a `setup` that says nothing is ended at the limit, as an error.
/// Test: This is the test.
#[test]
fn a_silent_setup_is_ended_at_the_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = fake(dir.path(), "exec sleep 30");
    let start = Instant::now();
    let why = broker_step(&exe, Duration::from_secs(1)).expect_err("silent");
    assert!(why.contains("no answer within 1 seconds"), "{why}");
    assert!(start.elapsed() < Duration::from_secs(20));
}

/// Why: tctl reads two lines of another crate; a changed text there would make
/// every install wait and then fail.
/// What: trusty-browser's source still prints both lines, and still starts a
/// refusal as tctl expects.
/// Test: This is the test.
#[test]
fn the_broker_lines_are_the_ones_trusty_browser_prints() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../trusty-browser/src/setup.rs");
    let text = std::fs::read_to_string(&source).expect("trusty-browser setup source");
    for line in [
        format!("mac.say(\"{BROKER_LINE}\")"),
        format!("mac.say(\"{BROKER_LINE} It starts at login.\")"),
    ] {
        assert!(text.contains(&line), "setup.rs no longer has `{line}`");
    }
    let cli = std::fs::read_to_string(source.with_file_name("cli.rs")).expect("cli source");
    assert!(
        cli.contains(&format!("\"{REFUSED} ")),
        "cli.rs no longer says it"
    );
}

/// Why: the two pages tell a reader to look for this in `tctl install --help`
/// to learn whether tctl opens the setup.
/// What: the long help of `install` names `trusty-browser setup`.
/// Test: This is the test.
#[test]
fn the_install_help_names_the_guided_setup() {
    use clap::CommandFactory;
    let mut cli = crate::cli::Cli::command();
    let install = cli.find_subcommand_mut("install").expect("install");
    let help = install.render_long_help().to_string();
    let words: Vec<&str> = help.split_whitespace().collect();
    assert!(words.join(" ").contains("`trusty-browser setup`"), "{help}");
}

/// A person at a terminal who named the browser, after a clean install.
fn end() -> Ending {
    Ending {
        named: true,
        attended: true,
        service_enabled: true,
        ready: true,
        code: 0,
    }
}

/// [`finish`] with injected programs: its code, its lines, and how often
/// `setup` got the terminal.
fn finish_with(end: Ending, has: Support, run: std::io::Result<i32>) -> (i32, String, u32) {
    let (calls, mut lines) = (Cell::new(0), Vec::new());
    let code = finish(
        Path::new(EXE),
        end,
        |_| has,
        |exe| {
            assert_eq!(exe, Path::new(EXE));
            calls.set(calls.get() + 1);
            run
        },
        &mut |line| lines.push(line.to_owned()),
    );
    (code, lines.join("\n"), calls.get())
}

/// What: `setup` gets the terminal once. Its 0 keeps the install's own code,
/// and every other code is the code of tctl.
/// Test: This is the test.
#[test]
fn a_named_install_hands_over_and_keeps_setups_exit_code() {
    for (install, setup, want) in [(0, 0, 0), (2, 0, 2), (0, 1, 1), (0, 130, 130), (2, 1, 1)] {
        let end = Ending {
            code: install,
            ..end()
        };
        let (code, _, calls) = finish_with(end, Support::Yes, Ok(setup));
        assert_eq!((code, calls), (want, 1), "{install} {setup}");
    }
}

/// Why: an interrupted setup must not read as a connected browser.
/// What: a failed, interrupted or unstartable setup says "not finished" or
/// "could not start", names the line that continues it, and is not exit 0.
/// Test: This is the test.
#[test]
fn an_unfinished_setup_is_named_with_the_line_that_continues_it() {
    for (run, text) in [
        (Ok(1), "not finished (exit code 1)"),
        (Ok(130), "not finished (exit code 130)"),
        (Err(std::io::Error::other("no such file")), "no such file"),
    ] {
        let (code, lines, _) = finish_with(end(), Support::Yes, run);
        assert_ne!(code, 0);
        assert!(lines.contains(text), "{lines}");
        assert!(
            lines.ends_with("To continue, run `/bin/dir/trusty-browser setup`"),
            "{lines}"
        );
        assert!(!lines.contains("connected"), "{lines}");
    }
}

/// Why: a bare or unattended run must wait for nobody, and a browser that is
/// not connected is no failure there.
/// What: no hand-over, the install's own exit code, and the one command as the
/// last line; a bare run does not even ask the release.
/// Test: This is the test.
#[test]
fn a_bare_or_unattended_install_asks_nothing_and_ends_with_the_command() {
    let bare = Ending {
        named: false,
        ..end()
    };
    let unattended = Ending {
        attended: false,
        ..end()
    };
    let no_service = Ending {
        service_enabled: false,
        ..end()
    };
    for case in [bare, unattended, no_service] {
        for install in [0, 2] {
            let case = Ending {
                code: install,
                ..case
            };
            let (code, lines, calls) = finish_with(case, Support::Yes, Ok(1));
            assert_eq!((code, calls), (install, 0), "{case:?}");
            let last = lines.lines().last().expect("a last line");
            assert!(last.contains("`tctl install trusty-browser`"), "{last}");
        }
    }
    finish(
        Path::new(EXE),
        bare,
        |_| panic!("a bare install asked the release"),
        |_| panic!("a bare install ran setup"),
        &mut |_| {},
    );
}

/// What: a terminal counts only without `--yes` and `--json`.
/// Test: This is the test.
#[test]
fn an_unattended_flag_wins_over_a_terminal() {
    assert!(attended_on(false, false, true));
    for (yes, json, terminal) in [
        (true, false, true),
        (false, true, true),
        (false, false, false),
    ] {
        assert!(!attended_on(yes, json, terminal), "{yes} {json} {terminal}");
    }
}

/// What: a release without `setup` gets every manual step, runs nothing and
/// keeps the install's exit code, with and without a person.
/// Test: This is the test.
#[test]
fn a_release_without_setup_gets_the_manual_steps() {
    for attended in [true, false] {
        let end = Ending { attended, ..end() };
        let (code, lines, calls) = finish_with(end, Support::No, Ok(0));
        assert_eq!((code, calls), (0, 0));
        for step in [
            "no guided setup",
            "/bin/dir/trusty-browser install-service --no-sign",
            "/bin/dir/trusty-browser extension-path",
            "chrome://extensions",
            "Load unpacked",
            "Connect",
        ] {
            assert!(lines.contains(step), "{step} missing in: {lines}");
        }
    }
}

/// What: an unclear answer prints its cause and the command, never the manual
/// steps; it fails only the run that owed the person a setup.
/// Test: This is the test.
#[test]
fn an_unclear_release_is_never_called_one_without_setup() {
    for (attended, want) in [(true, 1), (false, 0)] {
        let end = Ending { attended, ..end() };
        let unclear = Support::Unknown("killed at its deadline".to_owned());
        let (code, lines, calls) = finish_with(end, unclear, Ok(0));
        assert_eq!((code, calls), (want, 0));
        assert!(lines.contains("killed at its deadline"), "{lines}");
        assert!(lines.contains("`tctl install trusty-browser`"), "{lines}");
        assert!(!lines.contains("no guided setup"), "{lines}");
    }
}

/// What: after a failed install or broker step nothing is handed over; a named
/// run says Chrome is not connected and how to go on, a bare one is silent.
/// Test: This is the test.
#[test]
fn a_browser_that_is_not_ready_is_never_handed_over() {
    for named in [true, false] {
        let end = Ending {
            named,
            ready: false,
            code: 2,
            ..end()
        };
        let (code, lines, calls) = finish_with(end, Support::Yes, Ok(0));
        assert_eq!((code, calls), (2, 0));
        assert_eq!(lines.contains("Chrome is not connected"), named, "{lines}");
        assert_eq!(lines.contains("`tctl install trusty-browser`"), named);
    }
}

/// What: the child gets the one argument `setup`, and its code comes back.
/// Test: This is the test.
#[test]
fn the_terminal_run_passes_arguments_and_exit_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = fake(dir.path(), "exit 7");
    assert_eq!(on_terminal(&exe).expect("it ran"), 7);
    let log = std::fs::read_to_string(dir.path().join("trusty-browser.log")).expect("log");
    assert_eq!(log, "setup\n");
    assert!(on_terminal(Path::new("/nonexistent/trusty-browser")).is_err());
}

/// Why: Ctrl-C goes to tctl and to `setup`. tctl must live on to name the line
/// that continues, and `setup` must not inherit an ignored interrupt.
/// What: the fake sends the interrupt to its parent, this test process, and
/// then to itself. The test still runs, and the child's death is 130.
/// Test: This is the test.
#[test]
fn an_interrupted_setup_is_an_exit_code_of_its_own() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = fake(dir.path(), "kill -INT $PPID\nkill -INT $$\nexit 0");
    assert_eq!(on_terminal(&exe).expect("it ran"), 130);
}
