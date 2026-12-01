//! The pane reads and the two-step send of `ctx-cycle.py` (#12289).
//!
//! Why: a key typed into the wrong pane, or over a human's draft, is the
//! worst failure of the cycle; the script checks the pane before and after
//! each step and the port keeps every check.
//! What: [`capture`] and [`owner_ok`] read through [`super::SessionTmux`];
//! [`send_line`] types literally, checks the echo, presses Enter
//! separately and checks the box moved, every key through
//! [`super::PaneSender`]. A sender that is not live stops before the first
//! key with the keys it would send on stderr (#12289 AC1).
//! Test: `tests/ctxcycle_parity.rs` (every golden's tmux calls, in order),
//! `ctx_cycle_live_stops_before_the_first_key`.

use super::{Cx, Fail, cycle_err};
use crate::classify::matchers::strip_sgr;
use crate::input::{InputState, classify_input};
use crate::questions::ExactTarget;

/// `target(session)`: the exact-session target `=<session>:` (#8443).
fn target(session: &str) -> ExactTarget {
    ExactTarget::active_window(session)
}

/// `tmux(*args)` for a read: its stdout, or `CycleError(.., 8)`.
fn read(cx: &Cx<'_>, args: &[&str]) -> Result<String, Fail> {
    let verb = args.first().copied().unwrap_or_default();
    let (code, out) =
        cx.d.tmux
            .read(args)
            .map_err(|e| cycle_err(e.to_string(), 8))?;
    if code != 0 {
        // #12289: departure: the reader carries no stderr; the message names the exit code.
        return Err(cycle_err(format!("tmux {verb}: exit {code}"), 8));
    }
    // #12289: a capture that is not UTF-8 is read lossily (the script crashes).
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// `capture(session, history)`: `capture-pane -e -p [-S -80] -t =<s>:`.
pub(crate) fn capture(cx: &Cx<'_>, session: &str, history: bool) -> Result<String, Fail> {
    let t = target(session);
    let mut args = vec!["capture-pane", "-e", "-p"];
    if history {
        args.extend(["-S", "-80"]);
    }
    args.extend(["-t", t.as_target()]);
    read(cx, &args)
}

/// `owner_ok(session)`: the pane's session name is `session`.
fn owner_ok(cx: &Cx<'_>, session: &str) -> Result<bool, Fail> {
    let t = target(session);
    let out = read(
        cx,
        &[
            "display-message",
            "-p",
            "-t",
            t.as_target(),
            "#{session_name}",
        ],
    )?;
    Ok(crate::pystr::strip(&out) == session)
}

/// One `send-keys` call; a non-zero exit is `CycleError(.., 8)`.
fn send(cx: &Cx<'_>, args: &[&str]) -> Result<(), Fail> {
    match cx.d.sender.send(args) {
        Ok(0) => Ok(()),
        Ok(code) => Err(cycle_err(format!("tmux send-keys: exit {code}"), 8)),
        Err(e) => Err(cycle_err(e.to_string(), 8)),
    }
}

/// `text[:n]` by characters.
fn head(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}

/// `typed.startswith(head[:min(len(head), len(typed))])`.
fn echoes(typed: &str, head40: &str) -> bool {
    let n = head40.chars().count().min(typed.chars().count());
    typed.starts_with(head(head40, n))
}

/// `send_line(session, text, marker)`: the two-step send; see the module doc.
pub(crate) fn send_line(cx: &Cx<'_>, session: &str, text: &str, marker: bool) -> Result<(), Fail> {
    if !owner_ok(cx, session)? {
        return Err(cycle_err(
            format!("pane session name is not {session}: refusing to send"),
            8,
        ));
    }
    let (state, _) = classify_input(&capture(cx, session, true)?);
    if !state.accepts_input() {
        return Err(cycle_err(
            format!("input box is {state}: refusing to type"),
            8,
        ));
    }
    let t = target(session);
    let typed_keys = ["send-keys", "-t", t.as_target(), "-l", text];
    let enter_keys = ["send-keys", "-t", t.as_target(), "Enter"];
    if !cx.d.sender.live() {
        // #12289 AC1: departure: dry run until the Architect clears a live sender.
        for keys in [&typed_keys[..], &enter_keys[..]] {
            cx.eprint(&format!("would send: tmux {}", keys.join(" ")));
        }
        return Err(cycle_err(
            format!("dry run: no live sender: {} not sent", head(text, 40)),
            8,
        ));
    }
    send(cx, &typed_keys)?;
    cx.sleep(1);
    let (state, typed) = classify_input(&capture(cx, session, true)?);
    let head40 = head(text, 40);
    if state != InputState::Typed || !echoes(&typed, head40) || typed.is_empty() {
        let shown = crate::pystr::py_repr(head(&typed, 60));
        return Err(cycle_err(
            format!("echo mismatch (box {state}: {shown}): Enter not sent"),
            8,
        ));
    }
    if marker
        && !["supervisor", "Architect"]
            .iter()
            .any(|m| head(&typed, 70).contains(m))
    {
        return Err(cycle_err(
            "relay marker missing in the box: Enter not sent",
            8,
        ));
    }
    if !owner_ok(cx, session)? {
        return Err(cycle_err(
            format!("pane session name is not {session} before Enter"),
            8,
        ));
    }
    send(cx, &enter_keys)?;
    cx.sleep(1);
    let (state, typed) = classify_input(&capture(cx, session, true)?);
    if state == InputState::Typed && echoes(&typed, head40) {
        return Err(cycle_err("text still in the input box after Enter", 8));
    }
    Ok(())
}

/// `fresh_screen(session)`: no assistant text (`⏺`) at column 0 on screen.
pub(crate) fn fresh_screen(cx: &Cx<'_>, session: &str) -> Result<bool, Fail> {
    let screen = capture(cx, session, false)?;
    Ok(!crate::pystr::splitlines(&screen)
        .into_iter()
        .any(|l| strip_sgr(l).starts_with('\u{23fa}')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_compares_the_shorter_head() {
        assert!(echoes("/clear", "/clear"));
        assert!(echoes("/cl", "/clear"));
        assert!(!echoes("/other", "/clear"));
        assert_eq!(head("a\u{e9}bc", 2), "a\u{e9}");
    }
}
