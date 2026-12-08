//! `il_dashboard_sync.py [--dry-run] [--il-project P] [--pm-sweep] [--pm-root R] [--tasks-db DB]
//! [--only IL_ID] [--root ROOT] [--override-pm]` (#12294 W3e-3; the last two from freeze 2b2096bf06).
//!
//! Why: the drop-in for the script's command line, its stdout and its exit code.
//! What: [`run`] parses argv as `argparse` does (usage errors exit 2),
//! resolves the checkout defaults, the Architect config (owner name, PM
//! root) and the rig (parked PM repos), the two child commands, then runs
//! [`super::sync::sync`]. An exception the script would raise prints
//! `<Class>: <message>` and exits 1. #12294: no checkout, or a config that
//! does not load, exits 1 before any read or write.
//! Test: `ilsync_cli_goldens_replay_against_the_port`, `ilsync_goldens_replay_against_the_port`,
//! `a_bad_config_exits_1_before_any_call`.

use std::path::Path;
use std::time::Duration;

use super::run::Cx;
use super::sync::{Args, sync};
use crate::Clock;
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

const PROG: &str = "il_dashboard_sync.py";
const USAGE: &str = "usage: il_dashboard_sync.py [-h] [--dry-run] [--il-project IL_PROJECT]\n                            [--pm-sweep] [--pm-root PM_ROOT]\n                            [--tasks-db TASKS_DB] [--only IL_ID] [--root ROOT]\n                            [--override-pm]\n";
const HELP_TEXT: &str = "usage: il_dashboard_sync.py [-h] [--dry-run] [--il-project IL_PROJECT]\n                            [--pm-sweep] [--pm-root PM_ROOT]\n                            [--tasks-db TASKS_DB] [--only IL_ID] [--root ROOT]\n                            [--override-pm]\n\nil_dashboard_sync.py: one-way sync from the Architect's Intent Ledger tasks to\ndashboard T items.\n\noptions:\n  -h, --help            show this help message and exit\n  --dry-run\n  --il-project IL_PROJECT\n  --pm-sweep            also sweep PM ledgers (opt-in)\n  --pm-root PM_ROOT     PM ledgers root (implies --pm-sweep; default ~/trusty-\n                        mpm-projects)\n  --tasks-db TASKS_DB   tasks.db with token usage (default\n                        local/cache/tasks.db)\n  --only IL_ID          mirror one IL task onto its own items (il == IL_ID)\n                        and nothing else; no creates, closes or sweeps (ilio\n                        apply, ar-Ta5@1122)\n  --root ROOT           dashboard root (default DASHBOARD_ROOT / local/owner-\n                        queue)\n  --override-pm         let the IL pct replace a newer PM-event figure\n                        (progress basis starting `PM `)\n";

const fn flag(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: false,
    }
}

const fn value(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}

// #12294: freeze 2b2096bf06 adds `--only IL_ID` and `--override-pm`.
const OPTS: [Opt; 9] = [
    HELP,
    flag("--dry-run"),
    value("--il-project"),
    flag("--pm-sweep"),
    value("--pm-root"),
    value("--tasks-db"),
    value("--only"),
    value("--root"),
    flag("--override-pm"),
];

/// The steering label when no `owner_name` is configured.
pub const OWNER_FALLBACK: &str = "owner";

/// What one run reads.
pub struct Deps<'a> {
    /// The clock (`now_utc`, the PM ages).
    pub clock: &'a dyn Clock,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The whole environment, passed to every child.
    pub environ: &'a [(String, String)],
    /// The Architect checkout (the script's `ROOT`).
    pub checkout: Option<&'a Path>,
    /// The datg command when `DATG_CMD` is unset (the il port).
    pub datg: Vec<String>,
    /// The dashboard-db command when `DASHBOARD_DB_CMD` is unset (the dashboard-db port).
    pub dashboard: Vec<String>,
    /// How long a real run waits for another run's lock (`super::LOCK_WAIT` in the binary).
    pub lock_wait: Duration,
    /// The IL id prefix (the script's `prefix` argument; [`super::PREFIX`] in the binary).
    pub prefix: &'a str,
}

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

/// A command variable `shlex`-split, else the default.
fn command(d: &Deps<'_>, name: &str, default: &[String]) -> Result<Vec<String>, String> {
    match (d.env)(name).filter(|v| !v.is_empty()) {
        Some(v) => crate::secondary::shell::split(&v)
            .map_err(|e| format!("il_dashboard_sync: {name}: {e}\n")),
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
    // #12294: departure: the defaults and the config live in the checkout; none refuses.
    let Some(root) = d.checkout else {
        return no_checkout("il-dashboard-sync", "");
    };
    let at = |rel: &str| root.join(rel).to_string_lossy().into_owned();
    let env = |k: &str| (d.env)(k);
    let cfg = match crate::architect_config::load(root, &env) {
        Ok(c) => c,
        Err(e) => return done(String::new(), format!("il_dashboard_sync: {e}\n"), 1),
    };
    let rig = match crate::architect_config::load_rig(root, &env) {
        Ok(r) => r,
        Err(e) => return done(String::new(), format!("il_dashboard_sync: {e}\n"), 1),
    };
    let (datg, db) = match (
        command(d, "DATG_CMD", &d.datg),
        command(d, "DASHBOARD_DB_CMD", &d.dashboard),
    ) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(e), _) | (_, Err(e)) => return done(String::new(), e, 1),
    };
    let db_root = a.values[7].clone().filter(|v| !v.is_empty());
    let lock_root = db_root
        .clone()
        .or_else(|| (d.env)("DASHBOARD_ROOT").filter(|v| !v.is_empty()))
        .unwrap_or_else(|| at("local/owner-queue"));
    let pm_root = match a.values[4].clone().filter(|v| !v.is_empty()) {
        Some(r) => Some(r),
        None => a.flags[3].then(|| cfg.projects_root.clone()),
    };
    let sync_args = Args {
        dry_run: a.flags[1],
        il_project: a.values[2].clone().unwrap_or_else(|| at("local/il")),
        pm_root,
        tasks_db: a.values[5]
            .clone()
            .unwrap_or_else(|| at("local/cache/tasks.db")),
        lock_root,
        only: a.values[6].clone(),
        override_pm: a.flags[8],
    };
    let owner = if cfg.owner_name.is_empty() {
        OWNER_FALLBACK.to_owned()
    } else {
        cfg.owner_name
    };
    let cx = Cx {
        datg,
        db,
        environ: d.environ,
        db_root,
        clock: d.clock,
        owner,
        parked: rig.parked_projects,
        mirror_log: (d.env)("IL_SYNC_LOG")
            .filter(|v| !v.is_empty())
            .map_or_else(
                || root.join("local/cache/il-sync-overwrites.jsonl"),
                Into::into,
            ),
        needs_path: root.join("inbox/sweep-needs-proposal.json"),
        il_schedule: root.join("local/il-schedule.json"),
        env: d.env,
        lock_wait: d.lock_wait,
        prefix: d.prefix,
    };
    let (mut out, mut err) = (String::new(), String::new());
    match sync(&cx, &sync_args, &mut out, &mut err) {
        Ok(code) => done(out, err, code),
        Err(e) => {
            err.push_str(&format!("{e}\n"));
            done(out, err, 1)
        }
    }
}
