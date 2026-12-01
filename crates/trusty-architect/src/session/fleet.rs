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
//! logs the old and new priorities to `inbox/restart.log`.
//! Test: `tests/session_control_parity.rs` (`fleet_goldens_replay`),
//! `fleet_dry_run_stops_before_the_kill`.

use super::control::{ControlDeps, done, sleep_text, var};
use super::host::Bridge;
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
}

impl Run<'_, '_> {
    fn log(&self, msg: &str) -> Result<(), String> {
        self.ctx.log("", msg).map_err(|e| e.to_string())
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
    fn prompt(&self, t: &str) -> bool {
        let shows = |needle: &str| self.text(&["capture-pane", "-t", t, "-p"]).contains(needle);
        for _ in 0..60 {
            if shows("Claude Code") && shows("❯") {
                return true;
            }
            sleep_text(self.d.clock, "3");
        }
        false
    }

    /// The `--rc` steps for one session: `/rename`, `rename-window`, connect.
    fn remote(&self, s: &str, t: &str) -> Result<(), String> {
        let pane = Pane::new(self.bridge, s);
        if send_cmd(self.ctx, &pane, s, &format!("/rename {s}")).unwrap_or(false) {
            self.log(&format!("sent /rename {s}"))?;
        }
        sleep_text(self.d.clock, "3");
        let _ = self.bridge.call(Via::Raw, &["rename-window", "-t", t, s]);
        match rc_connect(self.ctx, &pane, s) {
            Ok(Ok(url)) => self.log(&format!("rc: {url}")),
            Ok(Err(why)) => self.log(&format!("rc: NOT-CONFIRMED ({why})")),
            Err(e) => self.log(&format!("rc: NOT-CONFIRMED ({e})")),
        }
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
    let rc = r.d.fleet.kill_server(socket).map_err(|e| e.to_string())?;
    r.log(&format!("kill-server rc={rc}"))?;
    sleep_text(r.d.clock, "3");
    if o.wait.1 > 0 {
        r.log(&format!(
            "waiting for an externally started tmux server on {socket}"
        ))?;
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
            r.log(&format!(
                "no external server after {}s; aborting resume",
                o.wait.0
            ))?;
            return Ok(1);
        }
        let xpid = r.text(&["display-message", "-p", "#{pid}"]);
        r.log(&format!(
            "external server found after {waited}s: pid={xpid} pri={}",
            r.pri(&xpid)
        ))?;
    }
    for s in &o.sessions {
        // The script logs whatever `tm` printed last, an error included.
        let said = r.d.fleet.resume(s).unwrap_or_else(|e| e.to_string());
        r.log(&format!("resume {s}: {}", last_line(&said)))?;
        sleep_text(r.d.clock, "4");
    }
    for s in &o.sessions {
        let t = format!("={s}:");
        if !r.prompt(&t) {
            r.log(&format!(
                "TIMEOUT waiting for Claude prompt in {s}; nothing sent"
            ))?;
            continue;
        }
        sleep_text(r.d.clock, "3");
        if o.rc {
            r.remote(s, &t)?;
        }
        let _ = r.bridge.call(
            Via::Raw,
            &["send-keys", "-t", &t, "-l", "/tm-session-resume"],
        );
        sleep_text(r.d.clock, "1");
        let _ = r.bridge.call(Via::Raw, &["send-keys", "-t", &t, "Enter"]);
        r.log(&format!("sent /tm-session-resume to {s}"))?;
    }
    let spid = r.text(&["display-message", "-p", "#{pid}"]);
    r.log(&format!("new server pid={spid} pri={}", r.pri(&spid)))?;
    for s in &o.sessions {
        let t = format!("={s}:");
        let pp = r.text(&["display-message", "-p", "-t", &t, "#{pane_pid}"]);
        r.log(&format!("{s} pane_pid={pp} pri={}", r.pri(&pp)))?;
    }
    r.log("done")?;
    Ok(0)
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
    };
    let (mut out, mut err) = (String::new(), String::new());
    match flow(&r, &o, &socket, &mut out, &mut err) {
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
