//! `session-relaunch.sh [--stop-tasks] [--rc] [--il <dir> [--il-session <n>]]
//! <session> [log]`: restart one PM pane under the current login (#12289).
//!
//! Why: a running Claude Code session keeps the login it started with;
//! restarting one pane leaves every other session untouched.
//! What: the `--il` ledger gate and resume text ([`il_resume`]), then
//! `/exit`, wait for the shell, `tm`, wait for a prompt, `/rename`,
//! `rename-window`, optional Remote Control, and `/tm-session-resume` or the
//! `--il` resume line ([`send_long`]). One log line per step, in the
//! script's format. The resume brief stays `relaunch_brief.py`, run as a
//! subprocess (still Python, W3a-1b).
//! Test: `tests/session_control_parity.rs` (`relaunch_goldens_replay`),
//! `relaunch_dry_run_stops_before_exit`.

use std::path::Path;

use super::control::{ControlDeps, done, first_word, sleep_text, stamp, var, would};
use super::host::{Bridge, script};
use crate::questions::ExactTarget;
use crate::rc::{Ctx, Log, Pane, RcError, Via, rc_connect, send_cmd};
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

/// The parsed command line.
#[derive(Default)]
struct Opts {
    stop: bool,
    rc: bool,
    il: Option<String>,
    ils: Option<String>,
    session: String,
    log: Option<String>,
}

fn usage(msg: &str) -> Outcome {
    done(String::new(), format!("usage: {msg}\n"), 2)
}

fn parse(prog: &str, args: &[String]) -> Result<Opts, Outcome> {
    let mut o = Opts::default();
    let mut i = 0;
    let value = |i: usize| args.get(i).filter(|v| !v.is_empty()).cloned();
    loop {
        match args.get(i).map_or("", String::as_str) {
            "--stop-tasks" => o.stop = true,
            "--rc" => o.rc = true,
            "--il" => {
                o.il = Some(value(i + 1).ok_or_else(|| usage("--il needs <project-dir>"))?);
                i += 1;
            }
            "--il-session" => {
                o.ils = Some(value(i + 1).ok_or_else(|| usage("--il-session needs <name>"))?);
                i += 1;
            }
            _ => break,
        }
        i += 1;
    }
    if o.ils.is_some() && o.il.is_none() {
        return Err(usage("--il-session needs --il"));
    }
    if o.ils
        .as_deref()
        .is_some_and(|n| n.contains('/') || n == "..")
    {
        return Err(usage("--il-session name must not contain '/'"));
    }
    // #12289: departure: bash's `$1: unbound variable` (exit 1) is a usage line.
    o.session = args.get(i).cloned().ok_or_else(|| {
        done(
            String::new(),
            format!("{prog}: the <session> argument is missing\n"),
            1,
        )
    })?;
    o.log = args.get(i + 1).filter(|v| !v.is_empty()).cloned();
    Ok(o)
}

/// What one relaunch drives.
struct Run<'a, 'b> {
    d: &'a ControlDeps<'b>,
    bridge: &'a Bridge<'a>,
    ctx: &'a Ctx<'a>,
    o: &'a Opts,
    /// `=<session>:`, the pane's exact target (#8443).
    t: ExactTarget,
    /// The relay marker's owner name; empty without `--il` or when unset.
    owner: String,
    out: String,
    err: String,
}

/// A step's result: `Ok(code)` ends the run with that code.
type Step<T> = Result<T, String>;

fn tmux_err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Run<'_, '_> {
    fn log(&self, msg: &str) -> Step<()> {
        self.ctx.log(&self.o.session, msg).map_err(tmux_err)
    }

    fn raw(&self, args: &[&str]) -> Step<String> {
        self.bridge.text(Via::Raw, args).map_err(tmux_err)
    }

    fn send(&self, args: &[&str]) -> Step<()> {
        self.bridge.call(Via::Raw, args).map(drop).map_err(tmux_err)
    }

    fn fg(&self) -> Step<String> {
        self.raw(&[
            "display",
            "-p",
            "-t",
            self.t.as_target(),
            "#{pane_current_command}",
        ])
    }

    /// `python3 relaunch_brief.py <args>`: stdout; its streams pass through.
    fn brief(&mut self, args: &[&str]) -> Option<(i32, String)> {
        let root = self.d.checkout?;
        match self.d.host.python(&script(root, "relaunch_brief.py"), args) {
            Ok((code, out, err)) => {
                self.err.push_str(&err);
                Some((code, out))
            }
            Err(e) => {
                self.err.push_str(&format!("python3: {e}\n"));
                None
            }
        }
    }
}

/// The ledger folder `--il` names, as the script finds it.
enum Ledger {
    /// `datg` layout; `--session <name>` when per-session.
    Datg(String),
    /// `dbatg` layout: the folder.
    Dbatg(String),
}

/// The `--il` gate: `Ok(None)` when the run must stop (logged), else the
/// rendered resume text.
fn il_resume(r: &mut Run<'_, '_>, il: &str) -> Step<Option<String>> {
    let root = r.d.checkout.map(Path::to_path_buf).unwrap_or_default();
    let sup = root.to_string_lossy().into_owned();
    if !Path::new(il).is_dir() {
        r.log(&format!("IL-MISSING {il}"))?;
        return Ok(None);
    }
    let base = format!("{il}/.trusty-mpm");
    let file = |p: String| Path::new(&p).is_file();
    let ledger = if let Some(n) = &r.o.ils {
        if file(format!("{base}/datg/{n}/state.json")) {
            Ledger::Datg(format!(" --session {n}"))
        } else if file(format!("{base}/dbatg/{n}/state.json")) {
            Ledger::Dbatg(format!("{base}/dbatg/{n}"))
        } else {
            r.log(&format!("IL-MISSING {il} (session {n})"))?;
            return Ok(None);
        }
    } else if file(format!("{base}/datg/state.json")) {
        Ledger::Datg(String::new())
    } else {
        // `for f in "$IL"/.trusty-mpm/dbatg/*/state.json`: no dot names.
        let mut found: Vec<String> = std::fs::read_dir(format!("{base}/dbatg"))
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| !n.starts_with('.'))
                    .filter(|n| file(format!("{base}/dbatg/{n}/state.json")))
                    .collect()
            })
            .unwrap_or_default();
        found.sort();
        match found.as_slice() {
            [one] => Ledger::Dbatg(format!("{base}/dbatg/{one}")),
            [] => {
                r.log(&format!("IL-MISSING {il}"))?;
                return Ok(None);
            }
            many => {
                r.log(&format!("IL-AMBIGUOUS {il} ({} dbatg ledgers)", many.len()))?;
                return Ok(None);
            }
        }
    };
    let dir = var(r.d.env, "RELAUNCH_BRIEF_DIR").unwrap_or_else(|| format!("{sup}/local/briefs"));
    let brief = format!("{dir}/relaunch-resume.md");
    if r.d.sender.live() {
        if !matches!(r.brief(&["sync", &brief]), Some((0, _))) {
            r.log(&format!("IL-BRIEF-WRITE-FAILED {brief}"))?;
            return Ok(None);
        }
    } else {
        // #12289 AC1: a dry run writes no brief.
        r.err.push_str(&format!(
            "would run: python3 {sup}/scripts/relaunch_brief.py sync {brief}\n"
        ));
    }
    let rendered = match &ledger {
        Ledger::Datg(arg) => {
            let cmd = format!("python3 {sup}/scripts/datg.py --project {il}{arg} digest");
            r.brief(&["render", "datg", &cmd])
        }
        Ledger::Dbatg(d) => {
            let crons = format!("{d}/cron-prompts.md");
            if file(crons.clone()) {
                r.brief(&["render", "dbatg", d, &crons])
            } else {
                r.brief(&["render", "dbatg", d])
            }
        }
    };
    let text = rendered
        .map(|(_, o)| o.trim_end_matches('\n').to_owned())
        .unwrap_or_default();
    if text.is_empty() {
        r.log(&format!("IL-BRIEF-RENDER-FAILED {brief}"))?;
        return Ok(None);
    }
    Ok(Some(text))
}

/// `grep -q '❯ 1. Exit and stop tasks'`: grep's `.` is any one character.
fn stop_dialog(screen: &str) -> bool {
    screen.split('\n').any(|line| {
        line.match_indices("❯ 1").any(|(i, m)| {
            let after = &line[i + m.len()..];
            after
                .chars()
                .next()
                .is_some_and(|c| after[c.len_utf8()..].starts_with(" Exit and stop tasks"))
        })
    })
}

/// `grep -v '^\s*$' | tail -3 | tr '\n' '|'`.
fn last_rows(screen: &str) -> String {
    let rows: Vec<&str> = screen.lines().filter(|l| !l.trim().is_empty()).collect();
    rows[rows.len().saturating_sub(3)..]
        .iter()
        .map(|l| format!("{l}|"))
        .collect()
}

/// `send_long`: type `line` in pieces of at most 300 characters, split
/// before a space, and press Enter once the box shows a prefix of 40+
/// characters of it. False (logged) when it never echoed.
fn send_long(r: &Run<'_, '_>, pane: &Pane<'_>, line: &str) -> Result<bool, RcError> {
    let tries = crate::rc::tries(r.ctx.env, "RC_ECHO_TRIES", 20);
    let chars: Vec<char> = line.chars().collect();
    let mut rest = &chars[..];
    let mut first = true;
    while rest.len() > 300 {
        let head = &rest[..300];
        let piece = match head.iter().rposition(|c| *c == ' ') {
            Some(p) if p > 0 => &head[..p],
            _ => head,
        };
        let text: String = piece.iter().collect();
        if first {
            pane.type_text(&text)?;
            first = false;
        } else {
            pane.or_press("C-u", || pane.type_text(&text))?;
        }
        rest = &rest[piece.len()..];
        r.d.clock.sleep(std::time::Duration::from_secs(1));
    }
    let tail: String = rest.iter().collect();
    // #12289: once any text is typed a failure clears it (C-u), as rc_send_cmd.
    if first {
        pane.type_text(&tail)?;
    } else {
        pane.or_press("C-u", || pane.type_text(&tail))?;
    }
    let shown = |b: String| b.strip_prefix("typed | ").map_or(b.clone(), str::to_owned);
    pane.or_press("C-u", || {
        for _ in 0..tries {
            crate::rc::sleep_env(r.d.clock, r.ctx.env, "RC_ECHO_SLEEP");
            let b = shown(pane.box_line()?);
            if b.chars().count() >= 40 && line.starts_with(&b) {
                pane.press("Enter")?;
                return Ok(true);
            }
        }
        let b = shown(pane.box_line()?);
        r.ctx
            .log(&r.o.session, &format!("NOT-ECHOED: IL resume (input: {b})"))?;
        if !b.is_empty() && line.starts_with(&b) {
            pane.press("C-u")?;
        }
        Ok(false)
    })
}

/// The keys a dry run would send from `at_shell` on, in order.
fn plan(r: &Run<'_, '_>, at_shell: bool, resume: Option<&str>) -> Vec<Vec<String>> {
    let s = &r.o.session;
    let t = r.t.as_target();
    let keys = |k: &[&str]| -> Vec<String> {
        ["send-keys", "-t", t]
            .iter()
            .chain(k)
            .map(|a| (*a).to_owned())
            .collect()
    };
    let mut v = Vec::new();
    if !at_shell {
        v.extend([keys(&["-l", "/exit"]), keys(&["Enter"])]);
    }
    v.extend([keys(&["-l", "tm"]), keys(&["Enter"])]);
    v.extend([keys(&["-l", &format!("/rename {s}")]), keys(&["Enter"])]);
    v.push(["rename-window", "-t", t, s].map(str::to_owned).to_vec());
    if r.o.rc {
        v.extend([
            keys(&["-l", &format!("/remote-control {s}")]),
            keys(&["Enter"]),
        ]);
    }
    let last = match resume {
        Some(text) => format!(
            "[{}Architect HH:MMZ] Architect answer: {text}",
            marker(&r.owner)
        ),
        None => {
            let snap = var(r.d.env, "SNAP")
                .map(|p| format!(" {p}"))
                .unwrap_or_default();
            format!("/tm-session-resume{snap}")
        }
    };
    v.extend([keys(&["-l", &last]), keys(&["Enter"])]);
    v
}

/// `${OWNER:+$OWNER }`: the marker's name and a space, or nothing (#12433).
fn marker(owner: &str) -> String {
    if owner.is_empty() {
        String::new()
    } else {
        format!("{owner} ")
    }
}

/// The steps after the gates; `Ok(code)` is the exit code.
fn flow(r: &mut Run<'_, '_>) -> Step<i32> {
    let resume = match r.o.il.clone() {
        Some(il) => match il_resume(r, &il)? {
            Some(text) => Some(text),
            None => return Ok(1),
        },
        None => None,
    };
    // #12433: the bundled script reads the owner after the brief, before
    // `/exit`; a config that does not load is logged, then exit 1.
    if resume.is_some() {
        match (r.d.owner)() {
            Ok(name) => r.owner = name,
            Err(e) => {
                r.ctx.append(&format!("{e}\n")).map_err(tmux_err)?;
                r.log("IL-CONFIG local/architect.json")?;
                return Ok(1);
            }
        }
    }
    let t = r.t.clone();
    let at_shell = r.fg()? == "zsh";
    if at_shell {
        r.log("already at shell")?;
    } else {
        let pane = Pane::new(r.bridge, &r.o.session);
        let st = first_word(&pane.box_line().map_err(tmux_err)?);
        if !matches!(st.as_str(), "empty" | "suggestion") {
            r.log(&format!("SKIP input={st}"))?;
            return Ok(1);
        }
    }
    if !r.d.sender.live() {
        // #12289 AC1: the binary stops before its first key.
        r.err
            .push_str(&would(&plan(r, at_shell, resume.as_deref())));
        r.out
            .push_str(&format!("{} SKIP dry run: no keys sent\n", r.o.session));
        return Ok(1);
    }
    if !at_shell {
        r.send(&["send-keys", "-t", t.as_target(), "-l", "/exit"])?;
        sleep_text(r.d.clock, "1");
        r.send(&["send-keys", "-t", t.as_target(), "Enter"])?;
        let mut ok = false;
        for _ in 0..20 {
            sleep_text(r.d.clock, "2");
            if r.fg()? == "zsh" {
                ok = true;
                break;
            }
            if stop_dialog(&r.raw(&["capture-pane", "-t", t.as_target(), "-p"])?) {
                if !r.o.stop {
                    r.log("STOPPED: background work running; rerun with --stop-tasks or Esc")?;
                    return Ok(1);
                }
                r.send(&["send-keys", "-t", t.as_target(), "Enter"])?;
            }
        }
        if !ok {
            let rows = last_rows(&r.raw(&["capture-pane", "-t", t.as_target(), "-p"])?);
            r.log(&format!("EXIT-FAILED: {rows}"))?;
            return Ok(1);
        }
        r.log("exited")?;
    }
    r.send(&["send-keys", "-t", t.as_target(), "-l", "tm"])?;
    r.send(&["send-keys", "-t", t.as_target(), "Enter"])?;
    let mut ok = false;
    for _ in 0..40 {
        sleep_text(r.d.clock, "3");
        let c = r.raw(&["capture-pane", "-t", t.as_target(), "-p"])?;
        if r.fg()? != "zsh" && c.split('\n').any(|l| l.starts_with('❯')) {
            ok = true;
            break;
        }
    }
    if !ok {
        r.log("LAUNCH-TIMEOUT")?;
        return Ok(1);
    }
    sleep_text(r.d.clock, "3");
    r.log("launched")?;
    let s = r.o.session.clone();
    let pane = Pane::new(r.bridge, &s);
    if !send_cmd(r.ctx, &pane, &s, &format!("/rename {s}")).map_err(tmux_err)? {
        return Ok(1);
    }
    r.log(&format!("sent /rename {s}"))?;
    sleep_text(r.d.clock, "3");
    // `2>/dev/null`, status ignored.
    let _ = pane.rename_window(&s);
    if r.o.rc {
        match rc_connect(r.ctx, &pane, &s).map_err(tmux_err)? {
            Ok(url) => r.log(&format!("rc: {url}"))?,
            Err(why) => r.log(&format!("rc: NOT-CONFIRMED ({why})"))?,
        }
    } else {
        r.log("rc: skipped (no --rc)")?;
    }
    if let Some(text) = resume {
        // #12433: `[${OWNER:+$OWNER }Architect HH:MMZ]`, as the bundled script.
        let when = stamp(r.d.clock, "%H:%MZ");
        let line = format!(
            "[{}Architect {when}] Architect answer: {text}",
            marker(&r.owner)
        );
        if !send_long(r, &pane, &line).map_err(tmux_err)? {
            return Ok(1);
        }
        r.log("sent IL resume")?;
    } else {
        let snap = var(r.d.env, "SNAP");
        let cmd = format!(
            "/tm-session-resume{}",
            snap.as_ref().map(|p| format!(" {p}")).unwrap_or_default()
        );
        if !send_cmd(r.ctx, &pane, &s, &cmd).map_err(tmux_err)? {
            return Ok(1);
        }
        r.log(&format!(
            "sent /tm-session-resume {}",
            snap.unwrap_or_default()
        ))?;
    }
    Ok(0)
}

/// Runs `session-relaunch.sh <args>`; see the module docs.
pub(crate) fn run(prog: &str, args: &[String], d: &ControlDeps<'_>) -> Outcome {
    let o = match parse(prog, args) {
        Ok(o) => o,
        Err(out) => return out,
    };
    // #12289: departure: the checkout at or above the working directory.
    let Some(root) = d.checkout else {
        return no_checkout(prog, "");
    };
    let path = o.log.clone().unwrap_or_else(|| {
        root.join("inbox")
            .join("relaunch.log")
            .to_string_lossy()
            .into_owned()
    });
    let _ = Path::new(&path).parent().map(std::fs::create_dir_all);
    let log = match Log::open(Path::new(&path)) {
        Ok(l) => l,
        Err(e) => return done(String::new(), format!("{prog}: {e}\n"), 1),
    };
    // The script sets these after sourcing rc-lib.sh, over the environment.
    let env = |k: &str| match k {
        "RC_ECHO_TRIES" => Some("40".to_owned()),
        "RC_ECHO_SLEEP" => Some("2".to_owned()),
        _ => (d.env)(k),
    };
    let bridge = Bridge {
        reads: d.tmux,
        sender: d.sender,
        raw: None,
        lib: var(d.env, "TMUX_SOCKET"),
    };
    let ctx = Ctx {
        tmux: &bridge,
        clock: d.clock,
        env: &env,
        log,
        tag_session: true,
    };
    let mut r = Run {
        d,
        bridge: &bridge,
        ctx: &ctx,
        t: ExactTarget::active_window(&o.session),
        o: &o,
        owner: String::new(),
        out: String::new(),
        err: String::new(),
    };
    // #12289: departure: a tmux call that cannot run fails the run (exit 1).
    match flow(&mut r) {
        Ok(code) => done(r.out, r.err, code),
        Err(e) => done(r.out, format!("{}{prog}: {e}\n", r.err), 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_dialog_and_rows_follow_grep() {
        assert!(stop_dialog("x\n❯ 1. Exit and stop tasks\n"));
        assert!(stop_dialog("  ❯ 1) Exit and stop tasks"));
        assert!(!stop_dialog("❯ 1 Exit and stop tasks"));
        assert!(!stop_dialog("❯ 2. Exit and stop tasks"));
        assert_eq!(last_rows("a\n \nb\n\nc\nd\n"), "b|c|d|");
        assert_eq!(last_rows(""), "");
    }
}
