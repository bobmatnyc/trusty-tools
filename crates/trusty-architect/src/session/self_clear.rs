//! `self-clear.sh [--live]`: the Architect's gated `/clear` and resume
//! prompt in its own pane (#12289).
//!
//! Why: the Architect refreshes its context without losing its place; the
//! Intent Ledger alone is the handoff, so the gate refuses on a stale one.
//! What: the freshness gate (`datg fresh` exit 0 and a recorded SESSION
//! block, else exit 4); without `--live` a dry-run line, exit 0. With it:
//! one waiter at a time ([`take_lock`]: an atomic `mkdir` holding the pid,
//! a dead pid is stale), the wake-suppress marker, wait for idle, `/clear`,
//! wait for idle again, the resume prompt; the lock and marker are removed
//! on every exit after the lock is taken. Each step logs
//! `<HH:MM:SSZ> self-refresh <msg>` to stdout and `inbox/self-clear.log`.
//! Test: `tests/session_control_parity.rs` (`self_clear_goldens_replay`),
//! `self_clear_dry_run_takes_no_lock`.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use super::control::{ControlDeps, done, first_word, sleep_text, stamp, var, would};
use super::host::Bridge;
use crate::input::{InputState, classify_input};
use crate::questions::ExactTarget;
use crate::rc::{Pane, Via, tries};
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

/// The prompt typed after `/clear`.
const RESUME: &str = "Resume from the Architect IL: run `python3 scripts/datg.py --project local/il digest` and `python3 scripts/dashboard-db.py summary`; do not run session_context_catchup.";

struct Run<'a, 'b> {
    d: &'a ControlDeps<'b>,
    bridge: &'a Bridge<'a>,
    pane: Pane<'a>,
    /// `=<s>:`, the Architect pane's exact target (#8443).
    t: ExactTarget,
    log_path: String,
    out: String,
    err: String,
}

type Step<T> = Result<T, String>;

/// An OS error as the C library prints it, without Rust's `(os error N)`.
fn strerror(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(i) => text[..i].to_owned(),
        None => text,
    }
}

fn e2s(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Run<'_, '_> {
    /// `echo "<stamp> self-refresh <msg>" | tee -a <log>`.
    fn log(&mut self, msg: &str) {
        let line = format!("{} self-refresh {msg}\n", stamp(self.d.clock, "%H:%M:%SZ"));
        self.out.push_str(&line);
        let res = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.log_path)
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if let Err(e) = res {
            self.err
                .push_str(&format!("tee: {}: {}\n", self.log_path, strerror(&e)));
        }
    }

    fn sleep_var(&self, name: &str, default: &str) {
        let v = var(self.d.env, name).unwrap_or_else(|| default.to_owned());
        sleep_text(self.d.clock, &v);
    }

    /// `input-state.py <t> | cut -d' ' -f2-`.
    fn box_line(&self) -> Step<String> {
        self.pane.box_line().map_err(e2s)
    }

    /// `box_sum`: the first 60 characters of the box line.
    fn box_sum(&self) -> Step<String> {
        Ok(self.box_line()?.chars().take(60).collect())
    }

    fn raw(&self, args: &[&str]) -> Step<(i32, Vec<u8>)> {
        self.bridge.call(Via::Raw, args).map_err(e2s)
    }

    /// `input-state.py --clear-poll <t>`: C-u only when the box still holds
    /// exactly a poller wake line.
    fn clear_poll(&self) -> Step<()> {
        let args = ["capture-pane", "-t", self.t.as_target(), "-p", "-e"];
        let (_, raw) = self.bridge.call(Via::Lib, &args).map_err(e2s)?;
        // A capture that is not UTF-8 crashes the script before its send.
        let Ok(text) = std::str::from_utf8(&raw) else {
            return Ok(());
        };
        if classify_input(text).0 == InputState::Poll {
            self.pane.press("C-u").map_err(e2s)?;
        }
        Ok(())
    }

    /// `idle [fresh]`: three good checks in a row, `SELF_CLEAR_POLL` apart.
    fn idle(&self, fresh: bool) -> Step<bool> {
        let mut ok = 0;
        for _ in 0..tries(self.d.env, "SELF_CLEAR_TRIES", 360) {
            let cap = self.raw(&[
                "capture-pane",
                "-t",
                self.t.as_target(),
                "-e",
                "-p",
                "-S",
                "-80",
            ])?;
            let cap = String::from_utf8_lossy(&cap.1)
                .trim_end_matches('\n')
                .to_owned();
            let state = first_word(&self.box_line()?);
            if state == "poll" {
                self.clear_poll()?;
            }
            let quiet = if fresh {
                self.d.host.turn_active(&cap) != 0
            } else {
                self.d.host.architect_idle() == 0
            };
            ok = if quiet && matches!(state.as_str(), "empty" | "suggestion") {
                ok + 1
            } else {
                0
            };
            if ok >= 3 {
                return Ok(true);
            }
            self.sleep_var("SELF_CLEAR_POLL", "5");
        }
        Ok(false)
    }

    /// `send <text>`: type into an empty box, check the echo, press Enter.
    fn send(&mut self, text: &str) -> Step<bool> {
        let pre = first_word(&self.box_line()?);
        if !matches!(pre.as_str(), "empty" | "suggestion") {
            let sum = self.box_sum()?;
            self.log(&format!(
                "box not empty before typing ({sum}); nothing typed"
            ));
            return Ok(false);
        }
        let t = self.t.clone();
        self.raw(&["send-keys", "-t", t.as_target(), "-l", text])?;
        self.sleep_var("SELF_CLEAR_ECHO", "1.5");
        let p: String = text.chars().take(60).collect();
        if !self.box_line()?.starts_with(&format!("typed | {p}")) {
            self.log(&format!("echo mismatch for {p}"));
            self.raw(&["send-keys", "-t", t.as_target(), "C-u"])?;
            self.sleep_var("SELF_CLEAR_ECHO", "1.5");
            let st = first_word(&self.box_line()?);
            if matches!(st.as_str(), "empty" | "suggestion" | "busy") {
                self.log("cleared own typed text after echo mismatch");
            } else {
                let sum = self.box_sum()?;
                self.log(&format!(
                    "STUCK TEXT: C-u did not empty the box after echo mismatch ({sum}); clear it by hand"
                ));
            }
            return Ok(false);
        }
        Ok(self.raw(&["send-keys", "-t", t.as_target(), "Enter"])?.0 == 0)
    }

    /// `il_ok`: `datg fresh` exit 0, then a digest with a SESSION block.
    fn il_ok(&self, root: &str) -> bool {
        let project = format!("{root}/local/il");
        if self.d.host.datg(&["--project", &project, "fresh"]).0 != 0 {
            return false;
        }
        let (code, out) = self.d.host.datg(&["--project", &project, "digest"]);
        let digest = out.trim_end_matches('\n');
        code == 0
            && !digest.is_empty()
            && !digest.split('\n').any(|l| l.starts_with("  none recorded"))
    }
}

/// `take_lock`: `Ok(true)` once this process holds `lock`.
///
/// Why: one `--live` waiter at a time; `mkdir` is atomic, and a lock whose
/// pid is dead (`kill -0` fails) is stale.
/// What: three tries: `mkdir` and write the pid; else a live holder refuses
/// (logged); an empty pid file waits 0.3 s twice (the holder is between its
/// `mkdir` and its write); otherwise the lock is removed and retried.
/// Test: `self_clear_goldens_replay` (the `sc_lock_*` cases).
fn take_lock(r: &mut Run<'_, '_>, lock: &Path) -> bool {
    for i in 1..=3 {
        if std::fs::create_dir(lock).is_ok() {
            if let Err(e) = std::fs::write(lock.join("pid"), format!("{}\n", r.d.host.pid())) {
                r.err.push_str(&format!("{}/pid: {e}\n", lock.display()));
            }
            return true;
        }
        let p = std::fs::read_to_string(lock.join("pid"))
            .map(|s| s.trim_end_matches('\n').to_owned())
            .unwrap_or_default();
        if !p.is_empty() && r.d.host.alive(&p) {
            r.log(&format!(
                "another self-clear --live is already waiting (pid {p}); exiting"
            ));
            return false;
        }
        if p.is_empty() && i < 3 {
            sleep_text(r.d.clock, "0.3");
            continue;
        }
        // `rm -rf`: a directory or a file.
        if lock.is_dir() {
            let _ = std::fs::remove_dir_all(lock);
        } else {
            let _ = std::fs::remove_file(lock);
        }
    }
    false
}

/// The steps once the lock is held; the exit code.
fn locked(r: &mut Run<'_, '_>) -> Step<i32> {
    if !r.idle(false)? {
        let sum = r.box_sum()?;
        r.log(&format!("never idle; nothing sent (box: {sum})"));
        return Ok(2);
    }
    if !r.send("/clear")? {
        return Ok(1);
    }
    r.log("sent /clear");
    r.sleep_var("SELF_CLEAR_SETTLE", "6");
    if !r.idle(true)? {
        r.log("not idle after clear");
        return Ok(3);
    }
    if !r.send(RESUME)? {
        return Ok(1);
    }
    r.log("sent resume prompt");
    Ok(0)
}

/// Runs `self-clear.sh <args>`; see the module docs.
pub(crate) fn run(prog: &str, args: &[String], d: &ControlDeps<'_>) -> Outcome {
    // #12289: departure: the checkout at or above the working directory
    // (the script used its own location, with no override: #10599).
    let Some(root) = d.checkout else {
        return no_checkout(prog, "");
    };
    let root_s = root.to_string_lossy().into_owned();
    let s = var(d.env, "ARCHITECT_SESSION").unwrap_or_else(|| "tm-architect".to_owned());
    let live = args.first().is_some_and(|a| a == "--live");
    let bridge = Bridge {
        reads: d.tmux,
        sender: d.sender,
        raw: None,
        lib: var(d.env, "TMUX_SOCKET"),
    };
    let mut r = Run {
        d,
        bridge: &bridge,
        pane: Pane::new(&bridge, &s),
        t: ExactTarget::active_window(&s),
        log_path: format!("{root_s}/inbox/self-clear.log"),
        out: String::new(),
        err: String::new(),
    };
    if !r.il_ok(&root_s) {
        r.log("IL stale or SESSION not recorded; update the Architect IL, nothing sent");
        return done(r.out, r.err, 4);
    }
    if !live {
        let line = format!(
            "dry run (pass --live to clear): IL fresh and SESSION recorded; would wait for idle in {}, send /clear, wait for idle, send the resume prompt\n",
            r.t.as_target()
        );
        return done(line, r.err, 0);
    }
    if !d.sender.live() {
        // #12289 AC1: the binary stops before the lock and its first key.
        let t = r.t.clone();
        let keys = |k: &[&str]| -> Vec<String> {
            ["send-keys", "-t", t.as_target()]
                .iter()
                .chain(k)
                .map(|a| (*a).to_owned())
                .collect()
        };
        let plan = [
            keys(&["-l", "/clear"]),
            keys(&["Enter"]),
            keys(&["-l", RESUME]),
            keys(&["Enter"]),
        ];
        r.err.push_str(&would(&plan));
        r.out.push_str(&format!("{s} SKIP dry run: no keys sent\n"));
        return done(r.out, r.err, 1);
    }
    let lock =
        var(d.env, "SELF_CLEAR_LOCK").unwrap_or_else(|| format!("{root_s}/inbox/self-clear.lock"));
    let suppress = var(d.env, "SELF_CLEAR_SUPPRESS")
        .unwrap_or_else(|| format!("{root_s}/inbox/wake-suppress"));
    if !take_lock(&mut r, Path::new(&lock)) {
        return done(r.out, r.err, 5);
    }
    // The marker makes the poller skip wakes until this run exits.
    if let Err(e) = OpenOptions::new().append(true).create(true).open(&suppress) {
        r.err
            .push_str(&format!("touch: {suppress}: {}\n", strerror(&e)));
    }
    let res = locked(&mut r);
    // `cleanup` on EXIT: the marker, then the lock.
    let _ = std::fs::remove_file(&suppress);
    let _ = std::fs::remove_dir_all(&lock);
    // #12289: departure: a tmux call that cannot run fails the run (exit 1).
    match res {
        Ok(code) => done(r.out, r.err, code),
        Err(e) => done(r.out, format!("{}{prog}: {e}\n", r.err), 1),
    }
}
