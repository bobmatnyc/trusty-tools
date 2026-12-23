//! `trusty-architect-session`: `effort-governor`, `effort-send`,
//! `turn-active`, `architect-idle`, `posted`, `relaunch-brief` (#12289).
//!
//! Why: one binary in place of the scripts, with their arguments,
//! stdout lines and exit codes.
//! What: [`run`] dispatches on the verb. The state file is `EFFORT_STATE`,
//! else `<checkout>/inbox/effort-state.json`; the ledger is `USAGE_LEDGER`,
//! else `usage.py`'s default under the checkout; the transcript directory is
//! `self-ctx.py`'s for the checkout under the install's config dir (#11821).
//! A path with neither its variable nor a checkout refuses the run (exit 1).
//! [`run_live`] wires the real tmux for reads and [`DryRunSender`] for keys;
//! it hands the control verbs to [`super::control::run_live`].
//! Test: `tests/session_parity.rs`, `tests/session_dry_run.rs`.

use std::path::{Path, PathBuf};

use super::effort::{
    LEVELS, Rd, commit, decide, live_sessions, load_state, reading, save_state, skip_sessions,
};
use super::idle::{check, newest_transcript};
use super::send::{SendCtx, effort_send};
use super::{DryRunSender, LiveReads, PaneSender, SessionTmux};
use crate::Clock;
use crate::classify::parse_pane;
use crate::poller::steps::usage::{UsagePaths, UtcTime, read_ledger};
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

/// The program name in messages.
pub const PROG: &str = "trusty-architect-session";

/// What one run reads and drives.
pub struct Deps<'a> {
    /// tmux reads: `capture-pane`, `list-sessions`.
    pub tmux: &'a dyn SessionTmux,
    /// Keys into a pane (`effort-send`).
    pub sender: &'a dyn PaneSender,
    /// The time and the echo wait.
    pub clock: &'a dyn Clock,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The Architect checkout, for the default paths.
    pub checkout: Option<&'a Path>,
    /// The home directory (the install's config dir falls back to it).
    pub home: &'a Path,
    /// Standard input (`turn-active`).
    pub stdin: &'a dyn Fn() -> std::io::Result<Vec<u8>>,
}

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// `$NAME` when set and non-empty, else `default(checkout)`, else a refusal.
fn path_of(
    d: &Deps<'_>,
    verb: &str,
    name: &str,
    default: impl FnOnce(&Path) -> Result<PathBuf, String>,
) -> Result<PathBuf, Outcome> {
    let fail = |e: String| done(String::new(), format!("{PROG} {verb}: {e}\n"), 1);
    match ((d.env)(name).filter(|v| !v.is_empty()), d.checkout) {
        (Some(v), _) => Ok(PathBuf::from(v)),
        (None, Some(root)) => default(root).map_err(fail),
        // #12289: departure: no variable and no checkout refuses (exit 1).
        (None, None) => Err(no_checkout(
            &format!("{PROG} {verb}"),
            &format!(" (or set {name})"),
        )),
    }
}

fn state_path(d: &Deps<'_>, verb: &str) -> Result<PathBuf, Outcome> {
    path_of(d, verb, "EFFORT_STATE", |r| {
        Ok(r.join("inbox").join("effort-state.json"))
    })
}

fn ledger_path(d: &Deps<'_>, verb: &str) -> Result<PathBuf, Outcome> {
    path_of(d, verb, "USAGE_LEDGER", |r| {
        UsagePaths::from_env(r, d.home, d.env)
            .map(|p| p.ledger)
            .map_err(|e| e.to_string())
    })
}

/// Runs `argv` (the verb first); see the module docs.
pub fn run(argv: &[String], d: &Deps<'_>) -> Outcome {
    let rest = argv.get(1..).unwrap_or_default();
    match argv.first().map(String::as_str) {
        Some(v @ "effort-governor") => governor(v, rest, d),
        Some(v @ "effort-send") => send(v, rest, d),
        Some("turn-active") => turn_active(d),
        Some(v @ "architect-idle") => idle(v, rest, d),
        // #12289 W3a-1b: posted.sh reads the pane; no key leaves this verb.
        Some("posted") => super::posted::posted(rest, d.tmux),
        Some("relaunch-brief") => super::brief::run(rest),
        _ => done(
            String::new(),
            format!(
                "usage: {PROG} effort-governor [--sessions a,b] [--commit SESSION LEVEL] | \
                 effort-send <session> <level> | turn-active | architect-idle [transcript] | \
                 posted <session> <since HH:MMZ> [self-name] | relaunch-brief sync|render ... | \
                 session-relaunch ... | self-clear [--live] | fleet-restart ... | ctx-cycle ...\n"
            ),
            2,
        ),
    }
}

/// The governor's command line, as `argparse` reads it.
#[derive(Debug, Default)]
struct GovArgs {
    sessions: Option<String>,
    commit: Option<(String, String)>,
}

/// `Ok(None)` for `-h`; `Err` is argparse's error message.
fn parse_gov(args: &[String]) -> Result<Option<GovArgs>, String> {
    let mut a = GovArgs::default();
    let mut extras = Vec::new();
    let mut i = 0;
    let plain = |s: &String| !s.starts_with('-') || s == "-";
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if arg == "--" {
            extras.extend(args[i..].iter().cloned());
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_owned())),
            _ => (arg.as_str(), None),
        };
        let opt = if name == "-h" {
            "--help"
        } else if name.len() > 2 && name.starts_with("--") {
            let hits: Vec<&str> = ["--help", "--sessions", "--commit"]
                .into_iter()
                .filter(|o| o.starts_with(name))
                .collect();
            hits.first()
                .copied()
                .filter(|_| hits.len() == 1)
                .unwrap_or("")
        } else {
            ""
        };
        match opt {
            "--help" => return Ok(None),
            "--sessions" => {
                let next = args.get(i).filter(|n| inline.is_none() && plain(n));
                i += usize::from(next.is_some());
                match inline.or_else(|| next.cloned()) {
                    Some(v) => a.sessions = Some(v),
                    None => return Err("argument --sessions: expected one argument".to_owned()),
                }
            }
            "--commit" => match (inline, args.get(i), args.get(i + 1)) {
                (None, Some(s), Some(l)) if plain(s) && plain(l) => {
                    a.commit = Some((s.clone(), l.clone()));
                    i += 2;
                }
                _ => return Err("argument --commit: expected 2 arguments".to_owned()),
            },
            _ => extras.push(arg.clone()),
        }
    }
    if extras.is_empty() {
        Ok(Some(a))
    } else {
        Err(format!("unrecognized arguments: {}", extras.join(" ")))
    }
}

/// `effort-governor.py [--sessions a,b] [--commit SESSION LEVEL]`.
fn governor(verb: &str, args: &[String], d: &Deps<'_>) -> Outcome {
    let me = format!("{PROG} {verb}");
    let usage = format!("usage: {me} [-h] [--sessions SESSIONS] [--commit SESSION LEVEL]\n");
    let a = match parse_gov(args) {
        Ok(Some(a)) => a,
        // #12289: the help text drops the script's dated owner attribution.
        Ok(None) => {
            return done(
                format!("{usage}\nEffort governor: pure decision step.\n"),
                String::new(),
                0,
            );
        }
        Err(e) => return done(String::new(), format!("{usage}{me}: error: {e}\n"), 2),
    };
    let crash = |e: String| done(String::new(), format!("{me}: {e}\n"), 1);
    let (ledger, state_file) = match (ledger_path(d, verb), state_path(d, verb)) {
        (Ok(l), Ok(s)) => (l, s),
        (Err(o), _) | (_, Err(o)) => return o,
    };
    let now = match UtcTime::from_unix(d.clock.now_unix()) {
        Ok(t) => t,
        Err(e) => return crash(e.to_string()),
    };
    let rd = match read_ledger(&ledger)
        .map_err(|e| e.to_string())
        .and_then(|r| reading(&r, now))
    {
        Ok(rd) => rd,
        Err(e) => return crash(e),
    };
    let (mut state, warn) = load_state(&state_file);
    let mut stderr: String = warn.map(|w| format!("{me}: {w}\n")).unwrap_or_default();
    if let Some((s, level)) = a.commit {
        if !LEVELS.contains(&level.as_str()) {
            return done(String::new(), format!("{stderr}bad level {level}\n"), 2);
        }
        return match commit(&mut state, &s, &level, rd.as_ref(), now)
            .and_then(|()| save_state(&state, &state_file))
        {
            Ok(()) => done(String::new(), stderr, 0),
            Err(e) => done(String::new(), format!("{stderr}{me}: {e}\n"), 1),
        };
    }
    // #12433: the skipped names come from the environment (bundled #10571 S1).
    let skip = skip_sessions(d.env);
    let sessions: Vec<String> = match a.sessions.filter(|s| !s.is_empty()) {
        Some(list) => list.split(',').map(str::to_owned).collect(),
        None => {
            let (names, warn) = live_sessions(d.tmux, &skip);
            stderr.extend(warn.map(|w| format!("{me}: {w}\n")));
            names
        }
    };
    match decide(&sessions, rd.as_ref(), &state, &skip) {
        Ok(changes) => {
            let lines: String = changes
                .iter()
                .map(|c| format!("{} {} {}\n", c.session, c.level, c.reason))
                .collect();
            done(lines, stderr, 0)
        }
        Err(e) => done(String::new(), format!("{stderr}{me}: {e}\n"), 1),
    }
}

/// `effort-governor.py --commit <s> <level>` as `effort-send.sh` runs it:
/// `Ok(stderr)` once saved, `Err(stderr)` on a failure.
fn commit_for_send(d: &Deps<'_>, session: &str, level: &str) -> Result<String, String> {
    let me = format!("{PROG} effort-governor");
    let paths =
        ledger_path(d, "effort-governor").and_then(|l| Ok((l, state_path(d, "effort-governor")?)));
    let (ledger, state_file) = paths.map_err(|o| o.stderr)?;
    let fail = |e: String| format!("{me}: {e}\n");
    let now = UtcTime::from_unix(d.clock.now_unix()).map_err(|e| fail(e.to_string()))?;
    let rows = read_ledger(&ledger).map_err(|e| fail(e.to_string()))?;
    let rd: Option<Rd> = reading(&rows, now).map_err(fail)?;
    let (mut state, warn) = load_state(&state_file);
    let warn: String = warn.map(fail).unwrap_or_default();
    commit(&mut state, session, level, rd.as_ref(), now)
        .and_then(|()| save_state(&state, &state_file))
        .map(|()| warn.clone())
        .map_err(|e| format!("{warn}{}", fail(e)))
}

/// `effort-send.sh <session> <level>`.
fn send(verb: &str, args: &[String], d: &Deps<'_>) -> Outcome {
    let commit = |s: &str, level: &str| commit_for_send(d, s, level);
    let ctx = SendCtx {
        tmux: d.tmux,
        sender: d.sender,
        clock: d.clock,
        env: d.env,
        commit: &commit,
    };
    effort_send(&format!("{PROG} {verb}"), args, &ctx)
}

/// `turn-active.py`: exit 0 running, 10 idle, 3 when it cannot tell.
fn turn_active(d: &Deps<'_>) -> Outcome {
    let cannot = |why: String| {
        let line = format!("turn-active: cannot tell ({why}); treat as busy\n");
        done(String::new(), line, 3)
    };
    // #12289: departure: raw bytes, no universal-newline translation.
    let bytes = match (d.stdin)() {
        Ok(b) => b,
        Err(e) => return cannot(format!("OSError: {e}")),
    };
    match std::str::from_utf8(&bytes) {
        // #12289: the frozen script read `parse_pane(...)["turn_active"]`, a
        // key fleet-classify.py's parse_pane never returns, so it exited 3
        // (KeyError) on every capture. The port computes the docstring's
        // reading: a spinner or "esc to interrupt" status, or a current-turn
        // WAITING line; background agent rows alone are not a turn.
        Ok(text) => done(
            String::new(),
            String::new(),
            if parse_pane(text).turn_active { 0 } else { 10 },
        ),
        Err(e) => cannot(format!(
            "UnicodeDecodeError: {}",
            crate::pyjson_file::decode_error(&bytes, &e)
        )),
    }
}

/// `architect-idle.py [transcript]`.
fn idle(verb: &str, args: &[String], d: &Deps<'_>) -> Outcome {
    let me = format!("{PROG} {verb}");
    let crash = |e: String| done(String::new(), format!("{me}: {e}\n"), 1);
    let path = match args.first() {
        Some(p) => Some(PathBuf::from(p)).filter(|p| !p.as_os_str().is_empty()),
        None => {
            let dir = match d.checkout {
                Some(root) => crate::install_paths::config_dir(d.home, d.env)
                    .map(|c| crate::self_ctx::default_dir(&c.path, &root.to_string_lossy())),
                None => return no_checkout(&me, " (or pass the transcript)"),
            };
            match dir
                .map_err(|e| e.to_string())
                .and_then(|dir| newest_transcript(&dir))
            {
                Ok(p) => p,
                Err(e) => return crash(e),
            }
        }
    };
    let Some(path) = path else {
        return done("unknown: no transcript\n".to_owned(), String::new(), 2);
    };
    match check(&path, d.clock.now_unix()) {
        Ok((code, why)) => {
            let shown = path.to_string_lossy();
            let base = shown.rsplit('/').next().unwrap_or_default();
            done(format!("{why} ({base})\n"), String::new(), code)
        }
        Err(e) => crash(e),
    }
}

/// [`run`] against the real tmux for reads, `-S $TMUX_SOCKET` when set, and
/// [`DryRunSender`] for keys: the binary sends nothing (#12289 AC1).
pub fn run_live(
    argv: &[String],
    clock: &dyn Clock,
    env: &dyn Fn(&str) -> Option<String>,
    checkout: Option<&Path>,
    home: &Path,
    stdin: &dyn Fn() -> std::io::Result<Vec<u8>>,
) -> Outcome {
    // #12289 W3a-3: ctx-cycle wires its own dry-run sender and datg.
    if argv.first().is_some_and(|v| v == "ctx-cycle") {
        return super::ctx_cycle::cli::run_live(&argv[1..], clock, env, checkout, home);
    }
    // #12289 W3a-2: the control verbs wire their own dry-run senders.
    if argv
        .first()
        .is_some_and(|v| super::control::CONTROL_VERBS.contains(&v.as_str()))
    {
        return super::control::run_live(argv, clock, env, checkout, home);
    }
    let reads = LiveReads::new(env("TMUX_SOCKET"));
    run(
        argv,
        &Deps {
            tmux: &reads,
            sender: &DryRunSender,
            clock,
            env,
            checkout,
            home,
            stdin,
        },
    )
}
