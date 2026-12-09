//! `il-cron.py [--dry-run] [--force] [--now ISO] [--list]` (#12294 W3e-2).
//!
//! Why: the drop-in for the script's command line, its stdout and its state file.
//! What: [`run`] parses argv as `argparse` does (usage errors exit 2, a bad
//! `--now` exits 2), resolves the paths and commands, then prints the state
//! (`--list`, `json.dumps(indent=1)`) or runs one [`super::step`] and prints
//! `ALERT <fingerprint>: <detail>` per alert. #12294: it exits 1 when a
//! cycle raised an error or config alert (the script exits 0), and a
//! `--list` of a state that does not load is an error, exit 1.
//! Test: `ilcron_cli_goldens_replay_against_the_port`, `ilcron_goldens_replay_against_the_port`.

use std::path::{Path, PathBuf};

use super::{Cx, Paths, load_state, step};
use crate::Clock;
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::ctxwatch::{ascii, parse_iso};
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

const PROG: &str = "il-cron.py";
const USAGE: &str = "usage: il-cron.py [-h] [--dry-run] [--force] [--now NOW] [--list]\n";
const HELP_TEXT: &str = "usage: il-cron.py [-h] [--dry-run] [--force] [--now NOW] [--list]\n\nRun due Intent Ledger cadence jobs.\n\noptions:\n  -h, --help  show this help message and exit\n  --dry-run   print due jobs, run nothing\n  --force     ignore the hourly gate and due times\n  --now NOW   ISO time to run at (default: now)\n  --list      print job state and exit\n";

const OPTS: [Opt; 5] = [
    HELP,
    Opt {
        long: "--dry-run",
        short: None,
        value: false,
    },
    Opt {
        long: "--force",
        short: None,
        value: false,
    },
    Opt {
        long: "--now",
        short: None,
        value: true,
    },
    Opt {
        long: "--list",
        short: None,
        value: false,
    },
];

/// What one run reads.
pub struct Deps<'a> {
    /// The time when `--now` is not given.
    pub clock: &'a dyn Clock,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The whole environment, passed to every child.
    pub environ: &'a [(String, String)],
    /// The Architect checkout (the script's `ROOT`), for the default paths.
    pub checkout: Option<&'a Path>,
    /// The datg command when `DATG_CMD` is unset (the il port).
    pub datg: Vec<String>,
    /// The il-archive command when `IL_ARCHIVE_CMD` is unset (the il-jobs verb).
    pub archive: Vec<String>,
}

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// The script's paths; #12294: a default with no checkout refuses (exit 1).
/// #12433 (bundled #10571): `ARCHITECT_INBOX_DIR` outranks `SUPERVISOR_INBOX_DIR`.
/// Test: `architect_inbox_dir_outranks_supervisor_inbox_dir_for_il_cron`.
///
/// # Errors
/// The exit-1 [`Outcome`] naming the variable to set.
pub fn paths(d: &Deps<'_>) -> Result<Paths, Outcome> {
    let var = |name: &str| (d.env)(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let rooted = |name: &str, rel: &str| -> Result<PathBuf, Outcome> {
        match (var(name), d.checkout) {
            (Some(v), _) => Ok(v),
            (None, Some(root)) => Ok(root.join(rel)),
            // #12294: departure: no variable and no checkout refuses (exit 1).
            (None, None) => Err(no_checkout("il-cron", &format!(" (or set {name})"))),
        }
    };
    let state = match var("IL_CRON_STATE") {
        Some(p) => p,
        // #12433: the poller's inbox first, as the bundled copy reads it.
        None => match var("ARCHITECT_INBOX_DIR") {
            Some(dir) => dir,
            None => rooted("SUPERVISOR_INBOX_DIR", "inbox")?,
        }
        .join("il-cron-state.json"),
    };
    Ok(Paths {
        schedule: rooted("IL_SCHEDULE", "local/il-schedule.json")?,
        state,
        briefs: var("IL_BRIEFS_DIR").or_else(|| d.checkout.map(|c| c.join("local/briefs"))),
    })
}

/// A command variable `shlex`-split, else the default.
fn command(d: &Deps<'_>, name: &str, default: &[String]) -> Result<Vec<String>, String> {
    match (d.env)(name).filter(|v| !v.is_empty()) {
        Some(v) => {
            crate::secondary::shell::split(&v).map_err(|e| format!("il-cron: {name}: {e}\n"))
        }
        None => Ok(default.to_vec()),
    }
}

/// `main(argv)`: see the module doc.
pub fn run(args: &[String], d: &Deps<'_>) -> Outcome {
    let a = match argparse::parse(args, &OPTS, false) {
        Parsed::Run(a) => a,
        Parsed::Help => return done(HELP_TEXT.into(), String::new(), 0),
        Parsed::Error(msg) => return done(String::new(), argparse::error(USAGE, PROG, &msg), 2),
    };
    let now = match a.values[3].as_deref().filter(|s| !s.is_empty()) {
        None => d.clock.now_unix(),
        Some(s) => match parse_iso(s) {
            Some(t) => t,
            None => return done(String::new(), "il-cron: bad --now\n".into(), 2),
        },
    };
    let p = match paths(d) {
        Ok(p) => p,
        Err(o) => return o,
    };
    if a.flags[4] {
        return match load_state(&p) {
            Ok(st) => done(format!("{}\n", ascii(&st.dump_pretty())), String::new(), 0),
            // #12294: departure: a state that does not load is an error, not `{}`.
            Err(e) => done(String::new(), format!("il-cron: error: {}\n", e.text), 1),
        };
    }
    let (datg, archive) = match (
        command(d, "DATG_CMD", &d.datg),
        command(d, "IL_ARCHIVE_CMD", &d.archive),
    ) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(e), _) | (_, Err(e)) => return done(String::new(), e, 1),
    };
    let cx = Cx {
        paths: &p,
        datg,
        archive,
        environ: d.environ,
    };
    let mut out = String::new();
    let alerts = step(now, a.flags[1], a.flags[2], &cx, &mut out);
    let mut failed = false;
    for (fp, detail) in &alerts {
        out.push_str(&format!("ALERT {fp}: {detail}\n"));
        // #12294: departure: an error or config alert exits 1 (the script exits 0).
        failed |= fp.starts_with("il-cron|error|") || fp.contains("|config|");
    }
    done(out, String::new(), i32::from(failed))
}
