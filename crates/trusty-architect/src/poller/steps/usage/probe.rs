//! `usage-probe.sh <session> <pane> <account>`: read `/usage` in one idle
//! pane into the ledger (#12030 P3c4; the script and the `rc-lib.sh` and
//! `input-state.py` steps it runs, Architect freeze 2088d57a4b).
//!
//! Why: the statusline cache exists only while the Architect session renders;
//! `/usage` is the fallback reading, needed right after an account change.
//! The script's ingest ran the unlocked Python writer; this port records
//! through [`super::cli::run`], which takes the ledger lock.
//! What: [`run`] reads the box as `input-state.py` does and skips (exit 2)
//! unless it is `empty` or `suggestion` and no turn runs; types `/usage`,
//! presses Enter once the box echoes it (else C-u when the box holds only
//! its own text, exit 1); waits for a `Resets` line below the capture taken
//! before the send (`fresh_lines`, #12195); presses Escape; and ingests
//! only those new lines with `--source usage-cmd`: exit 0 when a reading was
//! recorded, else 1. Log lines go to stdout as `<UTC> usage-probe <s> <pane>:
//! <msg>`. `RC_ECHO_TRIES`/`RC_ECHO_SLEEP` (20 x 1 s) and
//! `USAGE_WAIT_TRIES`/`USAGE_WAIT_SLEEP` (10 x 1 s) set the waits;
//! `TMUX_SOCKET` picks the server ([`probe_tmux`]).
//! Lifecycle: the only children are tmux calls, each bounded and reaped by
//! [`SystemTmux`]'s timeout; the poller's [`super::ScriptProbe`] bounds the
//! whole run.
//! Fail-Open Check: a failed capture reads as no box (`missing`, exit 2), no
//! pre-send baseline (an empty one too: exit 2 before any key, #12195) or
//! no `/usage` screen; a tmux timeout is a failed capture; only an ingest
//! that recorded a reading exits 0.
//! Divergences (tests/fixtures/9801/README.md): keys go through
//! [`send_guarded`], so a box [`input_state_for_send`] cannot read is
//! skipped (`probe_send_reading_fails_closed`); a pane that is not `%N` is
//! skipped before any tmux call; a `/usage` screen already in the pre-send
//! capture is not read (#12195, the script still reads it).
//! Test: `probe_matches_python_goldens`, `a_tmux_timeout_is_reaped_and_records_nothing`,
//! `a_stale_usage_screen_in_scrollback_records_nothing`,
//! `a_failed_pre_send_capture_sends_and_records_nothing`
//! (`tests/parity_usage_probe.rs`).

use super::cli;
use super::{UsageError, UsagePaths, UtcTime};
use crate::classify::input_state_for_send;
use crate::classify::matchers::strip_sgr;
use crate::input::{InputState, classify_input, send_guarded};
use crate::pystr::{is_space, splitlines, strip};
use crate::tmux::{Keys, NamedKey, PaneId, SystemTmux, Tmux, send_keys};
use crate::writers::{Outcome, outcome};
use crate::{Clock, input::SendReading};
use std::path::PathBuf;
use std::time::Duration;

/// The command the probe types.
const CMD: &str = "/usage";
/// `input-state.py` prints at most this many characters of box text.
const TEXT_MAX: usize = 100;

/// The three positional arguments; any after them are ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeArgs {
    /// The session name, used only in log lines.
    pub session: String,
    /// The pane, the tmux target.
    pub pane: String,
    /// The account the reading is recorded for.
    pub account: String,
}

impl ProbeArgs {
    /// The script's `${N:?name}` checks: each of the three must be set and
    /// non-empty, else `<prog>: <N>: <name>` on stderr and exit 1.
    ///
    /// # Errors
    /// The first missing or empty argument, as an [`Outcome`] to print.
    pub fn parse(prog: &str, argv: &[String]) -> Result<Self, Outcome> {
        let arg = |i: usize, name: &str| {
            argv.get(i - 1)
                .filter(|v| !v.is_empty())
                .cloned()
                .ok_or_else(|| outcome(String::new(), format!("{prog}: {i}: {name}\n"), 1))
        };
        Ok(Self {
            session: arg(1, "session")?,
            pane: arg(2, "pane")?,
            account: arg(3, "account")?,
        })
    }
}

/// What one probe run reads and drives.
pub struct Probe<'a> {
    /// The tmux server ([`probe_tmux`] in production).
    pub tmux: &'a dyn Tmux,
    /// The clock for log stamps, the waits and the reading's time.
    pub clock: &'a dyn Clock,
    /// The environment (`RC_ECHO_*`, `USAGE_WAIT_*`).
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The ledger and claude.json the ingest uses.
    pub paths: &'a UsagePaths,
}

/// `rc-lib.sh`'s `_rc_tmux`: `program`, with `-S $TMUX_SOCKET` when it is
/// set and non-empty.
pub fn probe_tmux(env: &dyn Fn(&str) -> Option<String>, program: impl Into<PathBuf>) -> SystemTmux {
    let tmux = match env("TMUX_SOCKET").filter(|s| !s.is_empty()) {
        Some(socket) => SystemTmux::with_socket(socket),
        None => SystemTmux::new(),
    };
    tmux.with_program(program)
}

/// Runs the probe; see the module docs. Never fails: an error is exit 1
/// with its text on stderr.
pub fn run(args: &ProbeArgs, probe: &Probe<'_>) -> Outcome {
    let mut r = Run {
        p: probe,
        args,
        stdout: String::new(),
        stderr: String::new(),
    };
    match r.steps() {
        Ok(code) => outcome(r.stdout, r.stderr, code),
        Err(e) => outcome(r.stdout, format!("{}usage-probe: {e}\n", r.stderr), 1),
    }
}

/// One box reading as `input-state.py` prints it for the probe.
struct BoxRead {
    /// The second field: `empty`, `typed`, `busy`, `missing`, ...
    state: String,
    /// Everything after the pane: `<state> | <text>`.
    line: String,
    /// The `-e` capture, when it succeeded.
    capture: Option<String>,
}

struct Run<'a, 'p> {
    p: &'a Probe<'p>,
    args: &'a ProbeArgs,
    stdout: String,
    stderr: String,
}

impl Run<'_, '_> {
    fn steps(&mut self) -> Result<i32, UsageError> {
        let Ok(pane) = PaneId::parse(&self.args.pane) else {
            self.log("skip: not a %N pane id")?;
            return Ok(2);
        };
        let first = self.read_box(&pane);
        if !matches!(first.state.as_str(), "empty" | "suggestion") {
            self.log(&format!("skip: input box is {}", first.state))?;
            return Ok(2);
        }
        // #12195: the pre-send capture; any `/usage` screen in it is an old one.
        // A failed or empty one leaves no baseline, so every later line would
        // read as new: skip before any key.
        let Some(before) = self.cap(&pane).filter(|c| !c.trim().is_empty()) else {
            self.log("skip: no pre-send capture")?;
            return Ok(2);
        };
        if before.contains("esc to interrupt") {
            self.log("skip: turn running")?;
            return Ok(2);
        }
        let reading: SendReading = input_state_for_send(first.capture.as_deref().unwrap_or(""));
        if !reading.accepts_input() {
            // #12030 P3c4 ruling probe_send_reading_fails_closed.
            self.log(&format!("skip: input box is {reading}"))?;
            return Ok(2);
        }
        if !self.send_cmd(&pane, reading)? {
            self.log("fail: /usage not echoed")?;
            return Ok(1);
        }
        let mut cap = String::new();
        for _ in 0..self.tries("USAGE_WAIT_TRIES", 10) {
            self.sleep("USAGE_WAIT_SLEEP");
            // #12195: only lines below the pre-send capture count.
            cap = fresh_lines(&before, &self.cap(&pane).unwrap_or_default());
            if cap.contains("Resets") {
                break;
            }
        }
        // The script ignores a failed key press; the ingest decides.
        let _ = send_keys(self.p.tmux, &pane, Keys::Named(&[NamedKey::Escape]));
        self.ingest(&cap)
    }

    /// `rc_send_cmd "/usage"`: type, wait for the echo, Enter. False when
    /// it never echoed (after C-u when the box holds only our own text).
    fn send_cmd(&mut self, pane: &PaneId, reading: SendReading) -> Result<bool, UsageError> {
        // The script ignores a failed send; the echo check then fails.
        let _ = send_guarded(self.p.tmux, pane, reading, Keys::Literal(CMD));
        for _ in 0..self.tries("RC_ECHO_TRIES", 20) {
            self.sleep("RC_ECHO_SLEEP");
            if echoed(&self.read_box(pane).line) {
                let _ = send_keys(self.p.tmux, pane, Keys::Named(&[NamedKey::Enter]));
                return Ok(true);
            }
        }
        let line = self.read_box(pane).line;
        self.log(&format!("NOT-ECHOED: {CMD} (input: {line})"))?;
        if box_is_ours(&self.read_box(pane).line) {
            let _ = send_keys(self.p.tmux, pane, Keys::Named(&[NamedKey::CtrlU]));
        }
        Ok(false)
    }

    /// `printf '%s\n' "$cap" | usage.py ingest --source usage-cmd --account <a>`.
    fn ingest(&mut self, cap: &str) -> Result<i32, UsageError> {
        let text = format!("{}\n", cap.trim_end_matches('\n'));
        let argv = ["ingest", "--source", "usage-cmd", "--account"]
            .map(str::to_owned)
            .into_iter()
            .chain([self.args.account.clone()])
            .collect::<Vec<_>>();
        let now = UtcTime::from_unix(self.p.clock.now_unix())?;
        let out = cli::run(&argv, &mut text.as_bytes(), self.p.paths, now);
        self.stdout.push_str(&out.stdout);
        self.stderr.push_str(&out.stderr);
        if out.code == 0 {
            self.log("ok")?;
            Ok(0)
        } else {
            self.log("fail: no /usage figures in the capture")?;
            Ok(1)
        }
    }

    /// `input-state.py <pane>`: a failed capture is `missing |`.
    fn read_box(&self, pane: &PaneId) -> BoxRead {
        let Ok(capture) = self
            .p
            .tmux
            .run(&["capture-pane", "-t", pane.as_target(), "-p", "-e"])
        else {
            return BoxRead {
                state: "missing".to_owned(),
                line: "missing |".to_owned(),
                capture: None,
            };
        };
        let (state, text) = classify_input(&capture);
        let name = match state {
            InputState::NoPrompt => {
                return BoxRead {
                    state: "no-prompt".to_owned(),
                    line: "no-prompt |".to_owned(),
                    capture: Some(capture),
                };
            }
            s if s.accepts_input() && turn_running(&capture) => "busy",
            s => s.as_str(),
        };
        let shown: String = text.chars().take(TEXT_MAX).collect();
        BoxRead {
            state: name.to_owned(),
            line: format!("{name} | {shown}"),
            capture: Some(capture),
        }
    }

    /// `_rc_cap`: the joined screen with history; `None` when the capture failed.
    fn cap(&self, pane: &PaneId) -> Option<String> {
        let args = [
            "capture-pane",
            "-t",
            pane.as_target(),
            "-p",
            "-J",
            "-S",
            "-200",
        ];
        self.p.tmux.run(&args).ok()
    }

    /// `seq 1 "${NAME:-default}"`: the whole part of a number, none below 1.
    fn tries(&self, name: &str, default: u64) -> u64 {
        match (self.p.env)(name).filter(|v| !v.is_empty()) {
            None => default,
            Some(v) => v
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n >= 1.0)
                // Truncation is `seq`'s own rounding of a fractional end.
                .map_or(0, |n| n.floor().min(u64::MAX as f64) as u64),
        }
    }

    /// `sleep "${NAME:-1}"`; a value `sleep` rejects waits not at all.
    fn sleep(&self, name: &str) {
        let secs = (self.p.env)(name)
            .filter(|v| !v.is_empty())
            .map_or(Some(1.0), |v| v.trim().parse::<f64>().ok());
        if let Some(d) = secs.and_then(|s| Duration::try_from_secs_f64(s).ok()) {
            self.p.clock.sleep(d);
        }
    }

    fn log(&mut self, msg: &str) -> Result<(), UsageError> {
        let stamp = UtcTime::from_unix(self.p.clock.now_unix())?.iso();
        let (s, pane) = (&self.args.session, &self.args.pane);
        self.stdout
            .push_str(&format!("{stamp} usage-probe {s} {pane}: {msg}\n"));
        Ok(())
    }
}

/// Why: `-S -200` keeps an earlier `/usage` screen in scrollback, and its
/// `Resets` lines would pass for this send's screen (#12195).
/// What: the lines of `after` below its overlap with `before`: the longest
/// run of `after`'s first lines that equals `before` from some line `d` on,
/// over every `d`. Both lose trailing newlines first, as a shell `$(...)`
/// does; the result is joined with `\n`. A fresh screen drawn in place whose
/// leading lines equal `before`'s tail loses those lines (fails closed).
/// Test: `fresh_lines_drop_the_overlap_with_the_pre_send_capture`,
/// `a_stale_usage_screen_in_scrollback_records_nothing`.
fn fresh_lines(before: &str, after: &str) -> String {
    let b: Vec<&str> = before.trim_end_matches('\n').split('\n').collect();
    let a: Vec<&str> = after.trim_end_matches('\n').split('\n').collect();
    let seen = (0..b.len())
        .map(|d| b[d..].iter().zip(&a).take_while(|(x, y)| x == y).count())
        .max()
        .unwrap_or(0);
    a[seen..].join("\n")
}

/// `_rc_echoed`: the box shows exactly the command, or the command and the
/// slash menu's description column after two or more spaces.
fn echoed(line: &str) -> bool {
    line.strip_prefix("typed | ")
        .and_then(|t| t.strip_prefix(CMD))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("  "))
}

/// `_rc_box_is_ours`: the box text, up to its first double space, is the
/// command repeated one or more times.
fn box_is_ours(line: &str) -> bool {
    let Some(text) = line.strip_prefix("typed | ") else {
        return false;
    };
    let mut rem = text.split("  ").next().unwrap_or("");
    if rem.is_empty() {
        return false;
    }
    while let Some(rest) = rem.strip_prefix(CMD) {
        rem = rest;
    }
    rem.is_empty()
}

/// `input-state.py`'s `turn_running`: "esc to interrupt" on or below the
/// last `❯` row, or the nearest column-0 row above it is a status line
/// (`<glyph> ` and a `…`).
fn turn_running(capture: &str) -> bool {
    let plain: Vec<String> = splitlines(capture).into_iter().map(strip_sgr).collect();
    let Some(idx) = plain.iter().rposition(|l| l.contains('❯')) else {
        return false;
    };
    if plain[idx..].iter().any(|l| l.contains("esc to interrupt")) {
        return true;
    }
    for l in plain[..idx].iter().rev() {
        let first = l.chars().next();
        if strip(l).is_empty() || first.is_some_and(is_space) || l.contains('─') {
            continue;
        }
        let mut c = l.chars();
        let glyph = c.next().is_some_and(|g| "·✢✳✶✻✽*∗".contains(g));
        return glyph && c.next() == Some(' ') && l.contains('…');
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_and_own_text_rules_match_rc_lib() {
        assert!(echoed("typed | /usage"));
        assert!(echoed("typed | /usage  Show plan usage"));
        assert!(!echoed("typed | /usage x"));
        assert!(!echoed("empty | "));
        assert!(box_is_ours("typed | /usage/usage"));
        assert!(box_is_ours("typed | /usage  menu"));
        assert!(!box_is_ours("typed | /usage draft"));
        assert!(!box_is_ours("typed | "));
        assert!(!box_is_ours("empty | "));
    }

    #[test]
    fn fresh_lines_drop_the_overlap_with_the_pre_send_capture() {
        let before = "old\n  Resets 1pm\n──\n❯ \n──\n";
        // Unchanged, and scrolled by one line: nothing is new.
        assert_eq!(fresh_lines(before, before), "");
        assert_eq!(fresh_lines(before, "  Resets 1pm\n──\n❯ \n──"), "");
        // A screen drawn after the send is kept, even when its text repeats.
        let after = "old\n  Resets 1pm\n  Resets 1pm\n──\n❯ \n──\n";
        assert_eq!(fresh_lines(before, after), "  Resets 1pm\n──\n❯ \n──");
        // No overlap: every line is new; a failed capture is empty.
        assert_eq!(fresh_lines("──\n❯ \n──", "a\n──"), "a\n──");
        assert_eq!(fresh_lines(before, ""), "");
    }

    #[test]
    fn turn_running_reads_the_status_line_above_the_box() {
        let rule = "────";
        assert!(turn_running(&format!(
            "✶ Working… (3s)\n{rule}\n❯ \n{rule}\n"
        )));
        assert!(!turn_running(&format!(
            "✻ Worked for 3m\n{rule}\n❯ \n{rule}\n"
        )));
        assert!(turn_running(&format!(
            "{rule}\n❯ \n{rule}\nesc to interrupt\n"
        )));
        assert!(!turn_running(&format!(
            "  esc to interrupt\n{rule}\n❯ \n{rule}\n"
        )));
        assert!(!turn_running("no prompt here\n"));
    }

    #[test]
    fn probe_args_need_three_non_empty_values() {
        let argv = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let ok = ProbeArgs::parse("p", &argv(&["s", "%1", "a@example.com", "extra"]));
        assert_eq!(ok.ok().map(|a| a.account).as_deref(), Some("a@example.com"));
        let err = ProbeArgs::parse("p", &argv(&["s", ""])).err();
        assert_eq!(
            err.map(|o| (o.code, o.stderr)),
            Some((1, "p: 2: pane\n".to_owned()))
        );
    }
}
