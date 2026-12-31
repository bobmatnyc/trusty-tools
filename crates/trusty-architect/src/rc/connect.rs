//! `rc-lib.sh`: type a command and submit it once the box echoes it, and
//! connect Remote Control unless it is already on (#12281).
//!
//! Why: `/rename <s>` names only the local session; the Remote Control name
//! comes from `/remote-control <s>`. An active connection is success and is
//! never toggled (see #10571), so a connection made by hand is not dropped.
//! What: [`send_cmd`] types with `send-keys -l`, polls the box
//! (`RC_ECHO_TRIES` x `RC_ECHO_SLEEP`, default 20 x 1 s) and presses Enter
//! on an echo, then reads the box again: a refused Enter, or text still in the
//! box, is `NOT-DELIVERED` (#14264). With no echo it logs `NOT-ECHOED` and
//! sends C-u only when the box holds
//! nothing but repeats of the command. [`connect`] is `rc_connect`.
//! Test: `echo_rules_match_rc_lib`, `grep_url_rules_match_rc_lib`,
//! `active_reads_the_last_twelve_lines`,
//! `an_enter_that_submits_nothing_is_not_reported_as_sent_14264`.

use std::time::Duration;

use super::pane::Pane;
use super::{Ctx, RcError};
use crate::Clock;
use crate::questions::rc::rc_from_capture;

/// `_rc_echoed`: the box shows exactly `cmd`, or `cmd` and the slash menu's
/// description column after two or more spaces.
pub(crate) fn echoed(line: &str, cmd: &str) -> bool {
    line.strip_prefix("typed | ")
        .and_then(|t| t.strip_prefix(cmd))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with("  "))
}

/// `_rc_box_is_ours`: the box text, up to its first double space, is `cmd`
/// repeated one or more times.
pub(crate) fn box_is_ours(line: &str, cmd: &str) -> bool {
    let Some(text) = line.strip_prefix("typed | ") else {
        return false;
    };
    let mut rem = text.split("  ").next().unwrap_or("");
    if rem.is_empty() || cmd.is_empty() {
        return false;
    }
    while let Some(rest) = rem.strip_prefix(cmd) {
        rem = rest;
    }
    rem.is_empty()
}

/// `seq 1 "${NAME:-default}"`: the whole part of a number, none below 1.
pub(crate) fn tries(env: &dyn Fn(&str) -> Option<String>, name: &str, default: u64) -> u64 {
    match env(name).filter(|v| !v.is_empty()) {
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
pub(crate) fn sleep_env(clock: &dyn Clock, env: &dyn Fn(&str) -> Option<String>, name: &str) {
    let secs = env(name)
        .filter(|v| !v.is_empty())
        .map_or(Some(1.0), |v| v.trim().parse::<f64>().ok());
    if let Some(d) = secs.and_then(|s| Duration::try_from_secs_f64(s).ok()) {
        clock.sleep(d);
    }
}

/// `rc_send_cmd <cmd>`: true once submitted, false when it never echoed or
/// Enter did not submit it.
pub(crate) fn send_cmd(
    ctx: &Ctx<'_>,
    pane: &Pane<'_>,
    s: &str,
    cmd: &str,
) -> Result<bool, RcError> {
    pane.type_text(cmd)?;
    // #12281: the callers gate the box empty before typing, so the text is
    // ours to clear when any later step fails.
    let pressed = pane.or_press("C-u", || {
        for _ in 0..tries(ctx.env, "RC_ECHO_TRIES", 20) {
            sleep_env(ctx.clock, ctx.env, "RC_ECHO_SLEEP");
            if echoed(&pane.box_line()?, cmd) {
                return pane.press("Enter").map(Some);
            }
        }
        let line = pane.box_line()?;
        ctx.log(s, &format!("NOT-ECHOED: {cmd} (input: {line})"))?;
        if box_is_ours(&pane.box_line()?, cmd) {
            pane.press("C-u")?;
        }
        Ok(None)
    })?;
    let Some(accepted) = pressed else {
        return Ok(false);
    };
    let lost = if accepted {
        lost_after_enter(ctx, pane, cmd)?
    } else {
        Some("tmux refused Enter")
    };
    if let Some(why) = lost {
        ctx.log(s, &format!("NOT-DELIVERED: {cmd} ({why})"))?;
    }
    Ok(lost.is_none())
}

/// `_rc_submit`'s check: why `cmd` was not submitted, or `None` when it was.
///
/// Why: #14264: tmux exits 0 for an Enter that the pane never takes.
/// What: reads the box up to 3 times, `RC_ECHO_SLEEP` apart, until it no
/// longer starts with `cmd`. A pane that cannot be read is not a delivery.
/// Test: `an_enter_that_submits_nothing_is_not_reported_as_sent_14264`.
fn lost_after_enter(
    ctx: &Ctx<'_>,
    pane: &Pane<'_>,
    cmd: &str,
) -> Result<Option<&'static str>, RcError> {
    let typed = format!("typed | {cmd}");
    for _ in 0..3 {
        sleep_env(ctx.clock, ctx.env, "RC_ECHO_SLEEP");
        let line = pane.box_line()?;
        if line.is_empty() || line.starts_with("missing") {
            return Ok(Some("pane not readable after Enter"));
        }
        if !line.starts_with(&typed) {
            return Ok(None);
        }
    }
    Ok(Some("still in the box after Enter"))
}

/// `_rc_url`: `grep -o 'https://claude.ai/code/session_[A-Za-z0-9]*' | tail -1`.
/// grep's `.` is any one character and `*` allows an empty id; both kept.
pub(crate) fn last_url(cap: &str) -> String {
    const HEAD: &str = "https://claude";
    const TAIL: &str = "ai/code/session_";
    let mut last = String::new();
    for line in cap.split('\n') {
        let mut from = 0;
        while let Some(i) = line[from..].find(HEAD) {
            let start = from + i;
            let after = &line[start + HEAD.len()..];
            let id = after
                .chars()
                .next()
                .and_then(|c| after[c.len_utf8()..].strip_prefix(TAIL));
            let Some(id) = id else {
                from = start + 1;
                continue;
            };
            let n = id.bytes().take_while(u8::is_ascii_alphanumeric).count();
            let end = line.len() - id.len() + n;
            last = line[start..end].to_owned();
            from = end;
        }
    }
    last
}

/// `_rc_dialog`: the "already active" dialog is on screen.
pub(crate) fn dialog(cap: &str) -> bool {
    ["Remote Control", "Disconnect this session", "Show QR code"]
        .iter()
        .all(|w| cap.contains(w))
}

/// `_rc_active`: one of the last 12 lines ends in `/rc` (the status line).
pub(crate) fn active(cap: &str) -> bool {
    let body = cap.strip_suffix('\n').unwrap_or(cap);
    let lines: Vec<&str> = body.split('\n').collect();
    rc_from_capture(&lines)
}

/// `rc_connect`: `Ok(url)` (`RC_URL`) or `Err(reason)` (`RC_FAIL`).
pub(crate) fn connect(
    ctx: &Ctx<'_>,
    pane: &Pane<'_>,
    s: &str,
) -> Result<Result<String, &'static str>, RcError> {
    let before = last_url(&pane.cap()?);
    let kept = || {
        if before.is_empty() {
            "already-active".to_owned()
        } else {
            before.clone()
        }
    };
    if active(&pane.cap()?) {
        ctx.log(s, "rc: already active (status line /rc), left alone")?;
        return Ok(Ok(kept()));
    }
    if !send_cmd(ctx, pane, s, &format!("/remote-control {s}"))? {
        return Ok(Err("/remote-control not echoed"));
    }
    // #12281: a failure after the submit closes what it opened with Escape.
    // `None` is the dialog, closed; its log line follows the key, so a log
    // failure cannot skip the Escape nor send a second one.
    let seen = pane.or_press("Escape", || {
        ctx.clock.sleep(Duration::from_secs(4));
        if dialog(&pane.cap()?) {
            pane.press("Escape")?;
            return Ok(None);
        }
        for _ in 0..8 {
            if pane.cap()?.contains("❯ Continue") {
                pane.press("Enter")?;
                ctx.clock.sleep(Duration::from_secs(2));
            }
            let url = last_url(&pane.cap()?);
            if !url.is_empty() && url != before {
                return Ok(Some(Ok(url)));
            }
            ctx.clock.sleep(Duration::from_secs(2));
        }
        Ok(Some(Err("rc not confirmed (no new session URL)")))
    })?;
    if let Some(done) = seen {
        return Ok(done);
    }
    ctx.log(s, "rc: already active (dialog), left alone")?;
    Ok(Ok(kept()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_rules_match_rc_lib() {
        let cmd = "/rename x";
        assert!(echoed("typed | /rename x", cmd));
        assert!(echoed("typed | /rename x  Rename the session", cmd));
        assert!(!echoed("typed | /rename x y", cmd));
        assert!(!echoed("typed | /rename x ", cmd));
        assert!(!echoed("empty | ", cmd));
        assert!(box_is_ours("typed | /rename x/rename x", cmd));
        assert!(box_is_ours("typed | /rename x  menu", cmd));
        assert!(!box_is_ours("typed | /rename x draft", cmd));
        assert!(!box_is_ours("typed | my own draft", cmd));
        assert!(!box_is_ours("typed | ", cmd));
        assert!(!box_is_ours("busy | /rename x", cmd));
    }

    #[test]
    fn grep_url_rules_match_rc_lib() {
        let a = "https://claude.ai/code/session_AB1";
        let b = "https://claude.ai/code/session_CD2";
        assert_eq!(last_url(&format!("x {a} y {b}-z\nno url\n")), b);
        assert_eq!(last_url(&format!("{a}\n{b}\n{a}\n")), a);
        assert_eq!(
            last_url("https://claudeXai/code/session_"),
            "https://claudeXai/code/session_"
        );
        assert_eq!(last_url("https://claude.ai/code/sess"), "");
        assert_eq!(last_url("https://claude\n.ai/code/session_A"), "");
        assert_eq!(last_url(""), "");
    }

    #[test]
    fn active_reads_the_last_twelve_lines() {
        let status = |s: &str| format!("{}{s}\n", "body\n".repeat(20));
        assert!(active(&status("  accept edits · /rc")));
        assert!(active(&status("/rc  ")));
        assert!(!active(&status("  · /rc failed")));
        assert!(!active(&status("x/rc")));
        assert!(!active(&format!("· /rc\n{}", "body\n".repeat(12))));
        assert!(active(&format!("· /rc\n{}", "body\n".repeat(11))));
        assert!(!active(""));
    }

    #[test]
    fn tries_follows_seq() {
        let env = |v: &'static str| move |_: &str| Some(v.to_owned());
        assert_eq!(tries(&|_: &str| None, "T", 20), 20);
        assert_eq!(tries(&env("3"), "T", 20), 3);
        assert_eq!(tries(&env("2.9"), "T", 20), 2);
        assert_eq!(tries(&env("0"), "T", 20), 0);
        assert_eq!(tries(&env("x"), "T", 20), 0);
    }
}
