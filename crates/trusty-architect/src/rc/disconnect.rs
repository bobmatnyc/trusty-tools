//! `rc-disconnect.sh <session>`: turn Remote Control off for one live
//! pane without killing it (#12281).
//!
//! Why: Remote Control on the questions session follows the open
//! interactive questions, so it is turned off when none waits.
//! What: [`disconnect`] skips unless RC is on and the box is
//! `empty`/`suggestion` with no turn running; types `/remote-control`
//! (echo-checked), which opens the "already active" dialog, moves the
//! selection to "Disconnect this session" (up to 5 looks) and presses Enter;
//! Escape closes the dialog when the option never shows. Exit 0
//! disconnected or already off, 2 skipped, 1 failed.
//! Test: the `disconnect_*` goldens in `tests/rc_parity.rs`.

use std::time::Duration;

use super::connect::{active, dialog, send_cmd};
use super::pane::Pane;
use super::{Ctx, RcError};
use crate::spec_drift::Outcome;

/// Runs the script for `s`; see the module docs.
pub(crate) fn disconnect(ctx: &Ctx<'_>, prog: &str, s: &str) -> Outcome {
    let mut stdout = String::new();
    match steps(ctx, s, &mut stdout) {
        Ok(code) => Outcome {
            stdout,
            stderr: String::new(),
            code,
        },
        // Fail closed: a tmux call that cannot run ends the run.
        Err(e) => Outcome {
            stdout: format!("{stdout}{s} failed {e}\n"),
            stderr: format!("{prog}: {s}: {e}\n"),
            code: 1,
        },
    }
}

fn steps(ctx: &Ctx<'_>, s: &str, out: &mut String) -> Result<i32, RcError> {
    let pane = Pane::new(ctx.tmux, s);
    let mut say = |line: &str| out.push_str(&format!("{s} {line}\n"));
    if !pane.has_session()? {
        say("skipped no such session");
        return Ok(2);
    }
    if !active(&pane.cap()?) {
        say("disconnected already off");
        return Ok(0);
    }
    // `cut -d' ' -f1` of the box line: its state.
    let line = pane.box_line()?;
    if !matches!(line.split(' ').next(), Some("empty" | "suggestion")) {
        ctx.log(s, "rc-disconnect SKIP: input busy/typed")?;
        say("skipped input busy");
        return Ok(2);
    }
    if !send_cmd(ctx, &pane, s, "/remote-control")? {
        say("failed /remote-control not echoed");
        return Ok(1);
    }
    ctx.clock.sleep(Duration::from_secs(3));
    // #12281: a failure while the dialog may be open closes it with Escape.
    let done = pane.or_press("Escape", || {
        for _ in 0..5 {
            if !dialog(&pane.cap()?) {
                ctx.clock.sleep(Duration::from_secs(1));
                continue;
            }
            if on_disconnect(&pane.cap()?) {
                pane.press("Enter")?;
                ctx.clock.sleep(Duration::from_secs(3));
                if active(&pane.cap()?) {
                    ctx.log(s, "rc-disconnect FAILED: still active")?;
                    say("failed still active");
                    return Ok(Some(1));
                }
                ctx.log(s, "rc-disconnect: RC off")?;
                say("disconnected");
                return Ok(Some(0));
            }
            pane.press("Down")?;
            ctx.clock.sleep(Duration::from_secs(1));
        }
        Ok(None)
    })?;
    if let Some(code) = done {
        return Ok(code);
    }
    pane.press("Escape")?;
    ctx.log(s, "rc-disconnect FAILED: no Disconnect option")?;
    say("failed no disconnect option");
    Ok(1)
}

/// `grep -q '❯.*Disconnect this session'`: the selection is on that option.
fn on_disconnect(cap: &str) -> bool {
    cap.split('\n').any(|l| {
        l.find('❯')
            .is_some_and(|i| l[i..].contains("Disconnect this session"))
    })
}
