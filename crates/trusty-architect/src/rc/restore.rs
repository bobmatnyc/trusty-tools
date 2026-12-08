//! `rc-restore.sh <session>...`: re-enable Remote Control and the session
//! name on live panes (#12281).
//!
//! Why: an account change drops Remote Control, and each pane then needs
//! `/rename <s>` and `/remote-control <s>` again; run on request, never for
//! every PM.
//! What: [`restore`] runs each session in turn and prints one line for it:
//! `<s> restored <url>`, `<s> skipped <why>` or `<s> failed <why>`. A pane
//! with a shell in front, `esc to interrupt` on screen, or a box that is not
//! `empty`/`suggestion` is skipped; else `/rename <s>`, 3 s, `rename-window`,
//! then `rc_connect`. Exit 0 all restored, 1 any failed, 2 none failed but
//! some skipped.
//! Test: the `restore_*` goldens in `tests/rc_parity.rs`.

use std::time::Duration;

use super::connect::{connect, send_cmd};
use super::pane::Pane;
use super::{Ctx, RcError};
use crate::spec_drift::Outcome;

/// One session's result.
enum Res {
    Restored,
    Skipped,
    Failed,
}

/// Runs every session; see the module docs.
pub(crate) fn restore(ctx: &Ctx<'_>, prog: &str, sessions: &[String]) -> Outcome {
    let mut out = Outcome {
        stdout: String::new(),
        stderr: String::new(),
        code: 0,
    };
    let (mut failed, mut skipped) = (false, false);
    for s in sessions {
        match one(ctx, s, &mut out.stdout) {
            Ok(Res::Restored) => {}
            Ok(Res::Skipped) => skipped = true,
            Ok(Res::Failed) => failed = true,
            Err(e) => {
                // Fail closed: a tmux call that cannot run ends this session.
                out.stdout.push_str(&format!("{s} failed {e}\n"));
                out.stderr.push_str(&format!("{prog}: {s}: {e}\n"));
                failed = true;
            }
        }
    }
    out.code = if failed {
        1
    } else if skipped {
        2
    } else {
        0
    };
    out
}

/// `restore_one`: prints the session's line.
fn one(ctx: &Ctx<'_>, s: &str, out: &mut String) -> Result<Res, RcError> {
    let pane = Pane::new(ctx.tmux, s);
    let mut say = |line: String| out.push_str(&format!("{s} {line}\n"));
    if !pane.has_session()? {
        ctx.log(s, "rc-restore FAILED: no such session")?;
        say("failed no such session".into());
        return Ok(Res::Failed);
    }
    let cmd = pane.foreground()?;
    if matches!(
        cmd.as_str(),
        "bash" | "zsh" | "sh" | "fish" | "dash" | "ksh"
    ) || cmd.starts_with('-')
    {
        ctx.log(s, &format!("rc-restore SKIP: foreground is {cmd}"))?;
        say(format!("skipped foreground is {cmd}"));
        return Ok(Res::Skipped);
    }
    if pane.screen()?.contains("esc to interrupt") {
        ctx.log(s, "rc-restore SKIP: busy")?;
        say("skipped busy".into());
        return Ok(Res::Skipped);
    }
    // `awk '{print $2}'` of `<pane> <state> | ...`.
    let line = pane.box_line()?;
    let st = line.split_whitespace().next().unwrap_or("");
    if !matches!(st, "empty" | "suggestion") {
        ctx.log(s, &format!("rc-restore SKIP: input={st}"))?;
        say(format!("skipped input={st}"));
        return Ok(Res::Skipped);
    }
    if !send_cmd(ctx, &pane, s, &format!("/rename {s}"))? {
        say("failed /rename not echoed".into());
        return Ok(Res::Failed);
    }
    ctx.log(s, &format!("sent /rename {s}"))?;
    ctx.clock.sleep(Duration::from_secs(3));
    pane.rename_window(s)?;
    match connect(ctx, &pane, s)? {
        Ok(url) => {
            ctx.log(s, &format!("rc: {url}"))?;
            say(format!("restored {url}"));
            Ok(Res::Restored)
        }
        Err(why) => {
            ctx.log(s, &format!("rc: NOT-CONFIRMED ({why})"))?;
            say(format!("failed {why}"));
            Ok(Res::Failed)
        }
    }
}
