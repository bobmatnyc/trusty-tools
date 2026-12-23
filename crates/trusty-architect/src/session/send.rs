//! `effort-send.sh <session> <level>`: the gated `/effort <level>` (#12289).
//!
//! Why: a command typed during a turn is queued, so the send happens only at
//! an idle prompt, and the state is committed only after Enter.
//! What: [`effort_send`] runs the script's steps in order on `=<session>:`:
//! the box must read empty or suggestion, the last 15 joined lines must show
//! no running turn, then type, wait `EFFORT_ECHO_SLEEP`, re-read the box,
//! press Enter and commit. Any gate failure is `<session> SKIP <reason>`,
//! exit 1. With a [`PaneSender`] that is not live it stops before typing.
//! Test: `tests/session_parity.rs` (`send_goldens_replay`),
//! `dry_run_prints_what_it_would_send_and_commits_nothing`.

use super::effort::LEVELS;
use super::{PaneSender, SessionError, SessionTmux};
use crate::Clock;
use crate::questions::ExactTarget;
use crate::rc::{box_line, sleep_env};
use crate::spec_drift::Outcome;

/// What one send reads and drives.
pub(crate) struct SendCtx<'a> {
    pub(crate) tmux: &'a dyn SessionTmux,
    pub(crate) sender: &'a dyn PaneSender,
    pub(crate) clock: &'a dyn Clock,
    pub(crate) env: &'a dyn Fn(&str) -> Option<String>,
    /// `effort-governor.py --commit <session> <level>`: its stderr either way.
    pub(crate) commit: &'a dyn Fn(&str, &str) -> Result<String, String>,
}

fn out(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// `box`: `input-state.py <t> | cut -d' ' -f2-`. A failed capture is
/// `missing |`; a capture that is not UTF-8 crashes the script: no line.
fn read_box(tmux: &dyn SessionTmux, t: &ExactTarget) -> Result<String, SessionError> {
    let (code, raw) = tmux.read(&["capture-pane", "-t", t.as_target(), "-p", "-e"])?;
    let shown = if code != 0 {
        "missing |".to_owned()
    } else {
        match std::str::from_utf8(&raw) {
            Ok(text) => box_line(text),
            Err(_) => return Ok(String::new()),
        }
    };
    // `cut -f2-` of `<t> <shown>`: everything after the first space.
    let line = format!("{} {shown}", t.as_target());
    Ok(line
        .split_once(' ')
        .map_or(line.clone(), |(_, r)| r.to_owned()))
}

/// `grep -Eq 'esc to interrupt|\([^)]*tokens\)'` on one line.
fn running_line(line: &str) -> bool {
    if line.contains("esc to interrupt") {
        return true;
    }
    // `(`, then no `)`, then `tokens)`: the paren before each `tokens)` opens.
    line.match_indices("tokens)").any(|(i, _)| {
        line[..i]
            .rfind(['(', ')'])
            .is_some_and(|p| line[p..].starts_with('('))
    })
}

/// `capture-pane -p -J | tail -n 15 | grep -Eq ...`.
fn turn_running(capture: &[u8]) -> bool {
    let text = String::from_utf8_lossy(capture);
    let body = text.strip_suffix('\n').unwrap_or(&text);
    if body.is_empty() {
        return false;
    }
    let lines: Vec<&str> = body.split('\n').collect();
    lines[lines.len().saturating_sub(15)..]
        .iter()
        .any(|l| running_line(l))
}

/// Runs `effort-send.sh <session> <level>`; see the module docs.
pub(crate) fn effort_send(prog: &str, argv: &[String], c: &SendCtx<'_>) -> Outcome {
    let arg = |i: usize| argv.get(i).filter(|a| !a.is_empty());
    let (Some(s), Some(level)) = (arg(0), arg(1)) else {
        let (n, name) = if arg(0).is_none() {
            (1, "session")
        } else {
            (2, "level")
        };
        return out(String::new(), format!("{prog}: {n}: {name}\n"), 1);
    };
    let skip = |why: &str| out(format!("{s} SKIP {why}\n"), String::new(), 1);
    if !LEVELS.contains(&level.as_str()) {
        return skip(&format!("bad level {level}"));
    }
    // #12289: a tmux call that cannot run is a skip (fail closed); the
    // script reads it as empty output and goes on.
    match gated(s, level, c) {
        Ok(Ok((sent, warn))) => out(sent, warn, 0),
        Ok(Err((why, stderr))) => out(format!("{s} SKIP {why}\n"), stderr, 1),
        Err(e) => skip(&e.to_string()),
    }
}

/// `Ok((stdout, stderr))` once sent, else `Err((skip reason, stderr))`.
type Step = Result<(String, String), (String, String)>;

fn gated(s: &str, level: &str, c: &SendCtx<'_>) -> Result<Step, SessionError> {
    // #12289: `=<s>:` through the exact-target type (#8443 lint).
    let t = ExactTarget::active_window(s);
    let skip = |why: String| Ok(Err((why, String::new())));
    let first = read_box(c.tmux, &t)?;
    let state = first.split(' ').next().unwrap_or_default();
    if !matches!(state, "empty" | "suggestion") {
        return skip(format!("input box is {state}"));
    }
    let (_, joined) = c
        .tmux
        .read(&["capture-pane", "-t", t.as_target(), "-p", "-J"])?;
    if turn_running(&joined) {
        return skip("turn running".to_owned());
    }
    let cmd = format!("/effort {level}");
    let typed: [&str; 5] = ["send-keys", "-t", t.as_target(), "-l", &cmd];
    let enter: [&str; 4] = ["send-keys", "-t", t.as_target(), "Enter"];
    if !c.sender.live() {
        // #12289 AC1: dry run until the Architect clears the live sender.
        let would = [typed.join(" "), enter.join(" ")]
            .map(|a| format!("would send: tmux {a}\n"))
            .concat();
        return Ok(Err((format!("dry run: {cmd} not sent"), would)));
    }
    c.sender.send(&typed)?;
    sleep_env(c.clock, c.env, "EFFORT_ECHO_SLEEP");
    let b = read_box(c.tmux, &t)?;
    let want = format!("typed | {cmd}");
    if b != want && !b.starts_with(&format!("{want}  ")) {
        return skip(format!("echo mismatch: {b}"));
    }
    c.sender.send(&enter)?;
    match (c.commit)(s, level) {
        Ok(warn) => Ok(Ok((format!("{s} SENT {cmd}\n"), warn))),
        Err(e) => Ok(Err(("commit failed".to_owned(), e))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_line_is_the_scripts_grep() {
        assert!(running_line("✻ Cogitating (3m · 4k tokens)"));
        assert!(running_line("press esc to interrupt"));
        assert!(!running_line("(done) 4k tokens)"));
        assert!(!running_line("4k tokens) no paren"));
        assert!(running_line("a (x) b (y tokens) c"));
        assert!(!turn_running(b""));
        let mut many = b"(1 tokens)\n".to_vec();
        many.extend(b"row\n".repeat(15));
        assert!(!turn_running(&many));
        assert!(turn_running(&many[..many.len() - 4]));
    }
}
