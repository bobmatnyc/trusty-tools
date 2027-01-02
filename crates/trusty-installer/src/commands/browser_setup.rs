//! What tctl asks of `trusty-browser setup`, and the hand-over to it (#14979).
//!
//! Why: `setup` owns the browser knowledge: it registers the broker, restarts
//! one of an old build, names a launchd job that is not ours, and guides the
//! person through Chrome. tctl calls it instead of holding a copy.
//! What: [`support`] finds out without side effects whether a release has
//! `setup`. [`broker_step`] runs it with no terminal, where it asks nothing, and
//! stops it at the line that says the broker runs the installed program; the
//! steps after that line need a person. [`finish`] ends an install: it gives a
//! person who named the browser the real `setup`, and every other run one line.
//! Test: `browser_setup_tests.rs`.

use std::io::{BufRead, BufReader, IsTerminal};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::content_step::{drain, last_line, spawn_piped, CommandRunner, UNKNOWN_VERB};

/// The one command that connects Chrome, and that continues after a problem.
pub const ENTRY: &str = "tctl install trusty-browser";

/// The guided verb of `trusty-browser`.
pub const SETUP_ARGS: [&str; 1] = ["setup"];

/// The question to a release: clap answers it before any verb runs.
pub const SETUP_HELP_ARGS: [&str; 2] = ["setup", "--help"];

/// How `setup` starts its line for a broker on the installed program. Alone it
/// means the broker already ran it; with text after it, `setup` started it.
pub(super) const BROKER_LINE: &str = "Broker: running on this build.";

/// How `setup` starts a refusal; the text after it ends with the next action.
pub(super) const REFUSED: &str = "Setup is not finished.";

/// How long [`broker_step`] waits; `setup` itself gives a start 20 seconds.
pub const BROKER_DEADLINE: Duration = Duration::from_secs(90);

/// Whether a trusty-browser release has the guided verb.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    /// It has `setup`.
    Yes,
    /// It answered that it does not know `setup`; it is older than that verb.
    No,
    /// It gave no clear answer; never read as [`Support::No`].
    Unknown(String),
}

/// Ask the release at `exe` whether it has `setup`, without side effects.
///
/// What: only clap's usage text for the verb is `Yes`, and only clap's own
/// "unrecognized subcommand" is `No`. A start error, a timeout, another exit
/// code or another text is `Unknown` with the cause.
/// Test: `only_a_clear_answer_counts_as_having_or_lacking_setup`.
pub fn support(exe: &Path, runner: &dyn CommandRunner) -> Support {
    let asked = format!("`{} {}`", exe.display(), SETUP_HELP_ARGS.join(" "));
    match runner.run(exe, &SETUP_HELP_ARGS) {
        Ok(out) if out.success && out.stdout.contains("trusty-browser setup") => Support::Yes,
        Ok(out) if out.code == Some(2) && out.stderr.contains(UNKNOWN_VERB) => Support::No,
        Ok(out) => {
            let code = out
                .code
                .map_or_else(|| "a signal".to_owned(), |c| format!("code {c}"));
            let last = last_line(&out.stderr)
                .or_else(|| last_line(&out.stdout))
                .unwrap_or("no output");
            Support::Unknown(format!("{asked} ended with {code}: {last}"))
        }
        Err(e) => Support::Unknown(format!("could not run {asked}: {e}")),
    }
}

/// What [`broker_step`] found or did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerRun {
    /// The broker already ran the installed program; nothing was restarted.
    Current,
    /// `setup` started or restarted it.
    Started,
}

/// Let `setup` bring the broker to the installed program, and stop it there.
///
/// Why: only `setup` knows whether the running broker is older than the
/// program on disk. It restarts an old one and leaves a current one alone.
/// What: closed input and piped output, so `setup` asks nothing and changes no
/// MCP entry. Its broker step is complete when it prints [`BROKER_LINE`]; the
/// child ends there, before it contacts Chrome. An end without that line, or
/// none within `limit`, is `Err` with the child's own words.
/// Test: `the_broker_step_stops_setup_before_the_steps_of_a_person`,
/// `a_broker_step_without_the_line_is_an_error_with_its_cause`,
/// `a_silent_setup_is_ended_at_the_limit`.
pub fn broker_step(exe: &Path, limit: Duration) -> Result<BrokerRun, String> {
    let deadline = Instant::now() + limit;
    let mut child =
        spawn_piped(exe, &SETUP_ARGS, &[]).map_err(|e| format!("could not run it: {e}"))?;
    let stderr = drain(child.stderr.take());
    let (tx, lines) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let mut last = String::new();
    let result = loop {
        match lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(line) => match line.trim().strip_prefix(BROKER_LINE) {
                Some("") => break Ok(BrokerRun::Current),
                Some(_) => break Ok(BrokerRun::Started),
                None => last = line,
            },
            Err(RecvTimeoutError::Timeout) => {
                break Err(format!("no answer within {} seconds", limit.as_secs()))
            }
            Err(RecvTimeoutError::Disconnected) => {
                // The output ended, so the cause follows at once.
                let err = stderr
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap_or_default();
                let err = String::from_utf8_lossy(&err);
                let said: Vec<&str> = err
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                break Err(match (said.is_empty(), last.trim()) {
                    (false, _) => said.join("; "),
                    (true, "") => "it ended without a word".to_owned(),
                    (true, last) => format!("it ended after: {last}"),
                });
            }
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// How one install run ended, as far as the browser is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ending {
    /// The person typed the browser's name.
    pub named: bool,
    /// A person is there: a terminal, and no unattended flag.
    pub attended: bool,
    /// `--no-service` / `TCTL_NO_SERVICE_BOOTSTRAP` did not opt out.
    pub service_enabled: bool,
    /// The browser is installed, and its broker step did not fail.
    pub ready: bool,
    /// The exit code of the install itself.
    pub code: i32,
}

/// Whether a person can answer questions in this run.
///
/// What: `setup` asks only when input and output are both a terminal, so tctl
/// asks for the same; `--yes` and `--json` mean unattended.
/// Test: `an_unattended_flag_wins_over_a_terminal`.
pub fn attended(yes: bool, json: bool) -> bool {
    attended_on(
        yes,
        json,
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
    )
}

fn attended_on(yes: bool, json: bool, terminal: bool) -> bool {
    terminal && !yes && !json
}

/// End an install of the browser at `exe` and return the exit code.
///
/// Why: one place decides who gets questions, and no path may leave the
/// impression that an unfinished setup is a connected browser.
/// What: named, attended, with the service allowed: `run` gets the terminal,
/// and a non-zero code of `setup` is the exit code; its zero keeps the
/// install's own. A release without `setup` gets the manual steps, an unclear
/// one says so. Every other run asks nothing and ends with [`ENTRY`]; that
/// Chrome is not connected there changes no exit code.
/// Test: `a_named_install_hands_over_and_keeps_setups_exit_code`,
/// `an_unfinished_setup_is_named_with_the_line_that_continues_it`,
/// `a_bare_or_unattended_install_asks_nothing_and_ends_with_the_command`,
/// `a_release_without_setup_gets_the_manual_steps`,
/// `an_unclear_release_is_never_called_one_without_setup`,
/// `a_browser_that_is_not_ready_is_never_handed_over`.
pub fn finish(
    exe: &Path,
    end: Ending,
    support: impl FnOnce(&Path) -> Support,
    run: impl FnOnce(&Path) -> std::io::Result<i32>,
    say: &mut dyn FnMut(&str),
) -> i32 {
    let failed = if end.code == 0 { 1 } else { end.code };
    if !end.ready {
        if end.named {
            say(&format!(
                "Chrome is not connected: trusty-browser is not ready, see the error above. \
                 Correct it, then run `{ENTRY}`"
            ));
        }
        return end.code;
    }
    if !end.named {
        say(&pointer());
        return end.code;
    }
    let hand_over = end.attended && end.service_enabled;
    match support(exe) {
        Support::No => {
            manual_steps(exe).iter().for_each(|l| say(l));
            end.code
        }
        Support::Unknown(why) => {
            say(&format!(
                "Chrome is not connected: could not find out whether this trusty-browser has \
                 the guided setup: {why}"
            ));
            say(&pointer());
            if hand_over {
                failed
            } else {
                end.code
            }
        }
        Support::Yes if !hand_over => {
            say(&pointer());
            end.code
        }
        Support::Yes => {
            let setup = format!("{} setup", exe.display());
            say(&format!("trusty-browser is installed. Next: `{setup}`"));
            match run(exe) {
                Ok(0) => end.code,
                Ok(code) => {
                    say(&format!(
                        "trusty-browser is installed, but its setup is not finished (exit code \
                         {code}). To continue, run `{setup}`"
                    ));
                    code
                }
                Err(e) => {
                    say(&format!(
                        "trusty-browser is installed, but its setup could not start: {e}. To \
                         continue, run `{setup}`"
                    ));
                    failed
                }
            }
        }
    }
}

/// The last line of a run that asks nothing.
pub fn pointer() -> String {
    format!("To connect Chrome to trusty-browser, run `{ENTRY}` in a terminal")
}

/// The steps for a release without `setup`; tctl runs none of them.
///
/// Test: `a_release_without_setup_gets_the_manual_steps`.
fn manual_steps(exe: &Path) -> Vec<String> {
    let exe = exe.display();
    vec![
        "This trusty-browser release has no guided setup. Connect Chrome by hand:".to_owned(),
        format!("  1. Run `{exe} install-service --no-sign` if the broker does not run, or runs an older version."),
        format!("  2. Run `{exe} extension-path`. It prints the extension folder."),
        "  3. In a Chrome profile that is signed in to a Google account, open \
         chrome://extensions and turn on Developer mode."
            .to_owned(),
        "  4. Click Load unpacked, press Cmd+Shift+G, paste the folder and select it.".to_owned(),
        "  5. Click the puzzle icon, then Trusty Browser, then Connect, then Allow.".to_owned(),
    ]
}

/// Run `exe setup` on this terminal and return its exit code.
///
/// Why: Ctrl-C reaches tctl and `setup` together. tctl must outlive it, or
/// nobody names the line that continues the setup.
/// What: the child inherits the terminal. While tctl listens for the
/// interrupt, its own default reaction is off; the child starts with the
/// default one, because `exec` resets a handler. A child that a signal ended
/// gives 128 plus the signal, as a shell reports it.
/// Test: `the_terminal_run_passes_arguments_and_exit_code`,
/// `an_interrupted_setup_is_an_exit_code_of_its_own`.
pub fn on_terminal(exe: &Path) -> std::io::Result<i32> {
    super::runtime::block_on(async {
        #[cfg(unix)]
        let _listening = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        let status = tokio::process::Command::new(exe)
            .args(SETUP_ARGS)
            .status()
            .await?;
        Ok(exit_code(status))
    })
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

#[cfg(test)]
#[path = "browser_setup_tests.rs"]
mod tests;
