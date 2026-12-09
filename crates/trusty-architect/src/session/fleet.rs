//! `fleet-restart.sh [--force] [--rc] [--wait-server SECONDS] <session>...`:
//! restart the fleet tmux server at normal priority (#12289).
//!
//! Why: a tmux server started under launchd background priority clamps every
//! pane (trusty-tools#8415); only a new server avoids it.
//! What: refuses unless every live session on the socket is in the list
//! (`--force` overrides) or when the socket cannot be listed; then
//! `kill-server`, optionally waits for an externally started server, resumes
//! each session through `tm sessions resume`, waits for its prompt, sends
//! `/tm-session-resume` (after `/rename` and Remote Control with `--rc`), and
//! logs the old and new priorities to `inbox/restart.log`. From the kill on
//! a failed log write is one stderr warning and the run goes on; the exit is
//! the last `log`'s status, as the script's.
//! Test: `tests/session_control_parity.rs` (`fleet_goldens_replay`),
//! `fleet_dry_run_stops_before_the_kill`,
//! `fleet_resumes_after_the_kill_when_the_log_fails`.

use std::cell::RefCell;

use super::control::{ControlDeps, done, sleep_text, var};
use super::host::Bridge;
use crate::questions::ExactTarget;
use crate::rc::{Ctx, Log, Pane, Via, rc_connect, send_cmd};
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

struct Opts {
    force: bool,
    rc: bool,
    /// `--wait-server` as given (logged verbatim) and its value.
    wait: (String, u64),
    sessions: Vec<String>,
}

fn parse(args: &[String]) -> Result<Opts, Outcome> {
    let mut o = Opts {
        force: false,
        rc: false,
        wait: ("0".to_owned(), 0),
        sessions: Vec::new(),
    };
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "--force" => o.force = true,
            "--rc" => o.rc = true,
            "--wait-server" => {
                let v = args.get(i + 1).cloned().unwrap_or_default();
                if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                    let msg = "fleet-restart: --wait-server needs a whole number of seconds\n";
                    return Err(done(String::new(), msg.to_owned(), 2));
                }
                let n = v.trim_start_matches('0').parse::<u64>().unwrap_or(
                    if v.trim_start_matches('0').is_empty() {
                        0
                    } else {
                        u64::MAX
                    },
                );
                o.wait = (v, n);
                i += 1;
            }
            _ => break,
        }
        i += 1;
    }
    o.sessions = args[i.min(args.len())..].to_vec();
    Ok(o)
}

/// `tail -1` of a command's output, as `$(...)` reads it.
fn last_line(out: &str) -> String {
    let body = out.strip_suffix('\n').unwrap_or(out);
    body.rsplit('\n')
        .next()
        .unwrap_or_default()
        .trim_end_matches('\n')
        .to_owned()
}

struct Run<'a, 'b> {
    d: &'a ControlDeps<'b>,
    bridge: &'a Bridge<'a>,
    ctx: &'a Ctx<'a>,
    /// The first `restart.log` write that failed after the kill.
    lost: RefCell<Option<String>>,
}

impl Run<'_, '_> {
    fn log(&self, msg: &str) -> Result<(), String> {
        self.ctx.log("", msg).map_err(|e| e.to_string())
    }

    /// The script's `log` after `kill-server`: a failed append is kept for
    /// one warning and the run goes on (#12289). True when written.
    fn note(&self, msg: &str) -> bool {
        match self.log(msg) {
            Ok(()) => true,
            Err(e) => {
                self.lost.borrow_mut().get_or_insert(e);
                false
            }
        }
    }

    /// A read on the socket with `2>/dev/null`: a failed call is empty output.
    fn text(&self, args: &[&str]) -> String {
        self.bridge.text(Via::Raw, args).unwrap_or_default()
    }

    /// `ps -o pri= -p <pid>`.
    fn pri(&self, pid: &str) -> String {
        self.d.host.ps_pri(pid)
    }

    /// Waits for `=<s>:` to show the Claude banner and a prompt (60 x 3 s).
    fn prompt(&self, t: &ExactTarget) -> bool {
        let shows = |needle: &str| {
            self.text(&["capture-pane", "-t", t.as_target(), "-p"])
                .contains(needle)
        };
        for _ in 0..60 {
            if shows("Claude Code") && shows("❯") {
                return true;
            }
            sleep_text(self.d.clock, "3");
        }
        false
    }

    /// The `--rc` steps for one session: `/rename`, `rename-window`, connect.
    fn remote(&self, s: &str, t: &ExactTarget) {
        let pane = Pane::new(self.bridge, s);
        if send_cmd(self.ctx, &pane, s, &format!("/rename {s}")).unwrap_or(false) {
            self.note(&format!("sent /rename {s}"));
        }
        sleep_text(self.d.clock, "3");
        let _ = self
            .bridge
            .call(Via::Raw, &["rename-window", "-t", t.as_target(), s]);
        match rc_connect(self.ctx, &pane, s) {
            Ok(Ok(url)) => self.note(&format!("rc: {url}")),
            Ok(Err(why)) => self.note(&format!("rc: NOT-CONFIRMED ({why})")),
            Err(e) => self.note(&format!("rc: NOT-CONFIRMED ({e})")),
        };
    }
}

/// The steps after the log is open; the exit code.
fn flow(
    r: &Run<'_, '_>,
    o: &Opts,
    socket: &str,
    out: &mut String,
    err: &mut String,
) -> Result<i32, String> {
    let (code, listed) = r
        .bridge
        .call(Via::Raw, &["list-sessions", "-F", "#{session_name}"])
        .unwrap_or((1, Vec::new()));
    let live = String::from_utf8_lossy(&listed)
        .trim_end_matches('\n')
        .to_owned();
    if code != 0 || live.is_empty() {
        r.log(&format!("REFUSED: cannot list sessions on {socket}"))?;
        return Ok(1);
    }
    let all = o.sessions.join(" ");
    let unlisted: String = live
        .split_whitespace()
        .filter(|l| !format!(" {all} ").contains(&format!(" {l} ")))
        .map(|l| format!(" {l}"))
        .collect();
    if !unlisted.is_empty() && !o.force {
        r.log(&format!(
            "REFUSED: live sessions not in the list:{unlisted} (checkpoint them, add them, or pass --force)"
        ))?;
        return Ok(1);
    }
    if !r.d.fleet.live() || !r.d.sender.live() {
        // #12289 AC1: the binary stops before the kill.
        err.push_str(&format!("would run: tmux -S {socket} kill-server\n"));
        for s in &o.sessions {
            err.push_str(&format!("would run: tm sessions resume {s}\n"));
            err.push_str(&format!(
                "would send: tmux -S {socket} send-keys -t ={s}: -l /tm-session-resume\n"
            ));
        }
        out.push_str("fleet-restart SKIP dry run: no server killed, no session resumed\n");
        return Ok(1);
    }
    sleep_text(r.d.clock, "8");
    let shown = if unlisted.is_empty() {
        " none"
    } else {
        &unlisted
    };
    r.log(&format!(
        "start; socket: {socket}; sessions: {all}; unlisted killed:{shown}"
    ))?;
    let old = r.d.host.pgrep_first("tmux new-session -A -d");
    r.log(&format!("old server pri: {}", r.pri(&old)))?;
    // #12289: departure: tmux's stderr is not appended to restart.log.
    // From the kill on every log is best-effort, as the script's `>>`: a
    // failed write is one warning and the resume loop always runs.
    match r.d.fleet.kill_server(socket) {
        Ok(rc) => r.note(&format!("kill-server rc={rc}")),
        // #12289: departure: the script logs the shell's rc for a tmux that
        // cannot run and goes on; the port logs the error and goes on.
        Err(e) => r.note(&format!("kill-server failed: {e}")),
    };
    sleep_text(r.d.clock, "3");
    if o.wait.1 > 0 {
        r.note(&format!(
            "waiting for an externally started tmux server on {socket}"
        ));
        let (mut waited, mut found) = (0u64, false);
        while waited < o.wait.1 {
            if !r
                .text(&["list-sessions", "-F", "#{session_name}"])
                .is_empty()
            {
                found = true;
                break;
            }
            sleep_text(r.d.clock, "2");
            waited += 2;
        }
        if !found {
            // The script's one exit before the resume loop.
            r.note(&format!(
                "no external server after {}s; aborting resume",
                o.wait.0
            ));
            return Ok(1);
        }
        let xpid = r.text(&["display-message", "-p", "#{pid}"]);
        r.note(&format!(
            "external server found after {waited}s: pid={xpid} pri={}",
            r.pri(&xpid)
        ));
    }
    for s in &o.sessions {
        // The script logs whatever `tm` printed last, an error included.
        let said = r.d.fleet.resume(s).unwrap_or_else(|e| e.to_string());
        r.note(&format!("resume {s}: {}", last_line(&said)));
        sleep_text(r.d.clock, "4");
    }
    for s in &o.sessions {
        let t = ExactTarget::active_window(s);
        if !r.prompt(&t) {
            r.note(&format!(
                "TIMEOUT waiting for Claude prompt in {s}; nothing sent"
            ));
            continue;
        }
        sleep_text(r.d.clock, "3");
        if o.rc {
            r.remote(s, &t);
        }
        let _ = r.bridge.call(
            Via::Raw,
            &["send-keys", "-t", t.as_target(), "-l", "/tm-session-resume"],
        );
        sleep_text(r.d.clock, "1");
        let _ = r
            .bridge
            .call(Via::Raw, &["send-keys", "-t", t.as_target(), "Enter"]);
        r.note(&format!("sent /tm-session-resume to {s}"));
    }
    let spid = r.text(&["display-message", "-p", "#{pid}"]);
    r.note(&format!("new server pid={spid} pri={}", r.pri(&spid)));
    for s in &o.sessions {
        let t = ExactTarget::active_window(s);
        let pp = r.text(&["display-message", "-p", "-t", t.as_target(), "#{pane_pid}"]);
        r.note(&format!("{s} pane_pid={pp} pri={}", r.pri(&pp)));
    }
    // The script's status is its last command's: `log "done"`.
    Ok(if r.note("done") { 0 } else { 1 })
}

/// Runs `fleet-restart.sh <args>`; see the module docs.
pub(crate) fn run(prog: &str, args: &[String], d: &ControlDeps<'_>) -> Outcome {
    let o = match parse(args) {
        Ok(o) => o,
        Err(out) => return out,
    };
    // #12289: departure: the checkout at or above the working directory.
    let Some(root) = d.checkout else {
        return no_checkout(prog, "");
    };
    let probe = Bridge {
        reads: d.tmux,
        sender: d.sender,
        raw: None,
        lib: None,
    };
    let socket = var(d.env, "TMUX_SOCKET")
        .or_else(|| {
            probe
                .text(Via::Raw, &["display-message", "-p", "#{socket_path}"])
                .ok()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| format!("/tmp/tmux-{}/default", d.host.uid())); // path-literal: allow (#11821; #12289 Python parity)
    let inbox = root.join("inbox");
    let _ = std::fs::create_dir_all(&inbox);
    let log = match Log::open(&inbox.join("restart.log")) {
        Ok(l) => l,
        Err(e) => return done(String::new(), format!("{prog}: {e}\n"), 1),
    };
    // #12289: departure: `trap '' HUP` is not ported; the binary never kills
    // its own server (AC1), so no hangup reaches it.
    let bridge = Bridge {
        reads: d.tmux,
        sender: d.sender,
        raw: Some(socket.clone()),
        lib: Some(socket.clone()),
    };
    let ctx = Ctx {
        tmux: &bridge,
        clock: d.clock,
        env: d.env,
        log,
        tag_session: false,
    };
    let r = Run {
        d,
        bridge: &bridge,
        ctx: &ctx,
        lost: RefCell::new(None),
    };
    let (mut out, mut err) = (String::new(), String::new());
    let result = flow(&r, &o, &socket, &mut out, &mut err);
    // #12289: one warning for the record lost after the kill.
    if let Some(e) = r.lost.borrow().as_ref() {
        err.push_str(&format!("{prog}: warning: {e}; the restart went on\n"));
    }
    match result {
        Ok(code) => done(out, err, code),
        Err(e) => done(out, format!("{err}{prog}: {e}\n"), 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_line_is_tail_dash_one() {
        assert_eq!(last_line("a\nb\n"), "b");
        assert_eq!(last_line("a\nb"), "b");
        assert_eq!(last_line("a\n\n"), "");
        assert_eq!(last_line(""), "");
    }
}
