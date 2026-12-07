//! `hydrate.py [--since SINCE] [--json] [--max-lines N]` (#12290 W3b-1).
//!
//! Why: the drop-in for the script's command line and output.
//! What: [`run`] parses argv as `argparse` does (usage errors exit 2), then
//! [`gather`]s the report and prints the markdown or `json.dumps(indent=1,
//! ensure_ascii=False)`. A bad `--since` exits 2 with `hydrate: <reason>`.
//! #12290: an exception the script does not catch is `hydrate: error:
//! <Class>: <text>`, exit 1, and no checkout refuses, exit 1.
//! Test: `hydrate_goldens_replay_against_the_port`, `hydrate_cli_goldens_replay_against_the_port`.

use std::path::{Path, PathBuf};

use super::fleet::{architect_report, dashboard_items, live_sessions, pm_reports, unread_mcp};
use super::render::render;
use super::{Cx, Fail, fmt_min, resolve_since};
use crate::Clock;
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::bootstrap::{command_var, done};
use crate::il::Json;
use crate::spec_drift::Outcome;

const PROG: &str = "hydrate.py";
const USAGE: &str = "usage: hydrate.py [-h] [--since SINCE] [--json] [--max-lines MAX_LINES]\n";
const HELP_TEXT: &str = "usage: hydrate.py [-h] [--since SINCE] [--json] [--max-lines MAX_LINES]\n\nhydrate.py: one compact report of everything that changed in the fleet since\nBob's last chat message (stdlib only).\n\noptions:\n  -h, --help            show this help message and exit\n  --since SINCE         auto | 30m | 2h | 1d | ISO | epoch (default auto)\n  --json                print the full structure as JSON\n  --max-lines MAX_LINES\n";

const OPTS: [Opt; 4] = [
    HELP,
    Opt {
        long: "--since",
        short: None,
        value: true,
    },
    Opt {
        long: "--json",
        short: None,
        value: false,
    },
    Opt {
        long: "--max-lines",
        short: None,
        value: true,
    },
];

/// What one run reads.
pub struct Deps<'a> {
    /// `now`.
    pub clock: &'a dyn Clock,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The whole environment, passed to every child.
    pub environ: &'a [(String, String)],
    /// The Architect checkout (the script's `REPO`).
    pub checkout: Option<&'a Path>,
    /// The datg command when `DATG_CMD` is unset (the il port).
    pub datg: Vec<String>,
    /// The dashboard command when `DASHBOARD_DB_CMD` is unset (the dashboard-db port).
    pub dashboard: Vec<String>,
}

/// Why: the whole report as one structure.
/// What: `gather(since_arg, now)`: the window, then the Architect's report,
/// the PM reports, the D/B rows and the MCP rows, read in parallel, in the
/// script's key order.
/// Test: `hydrate_goldens_replay_against_the_port`.
pub fn gather(since_arg: &str, now: f64, cx: &Cx<'_>) -> Result<Json, Fail> {
    let (since, label) = resolve_since(since_arg, now, cx)?;
    let (arch, pms, db, mcp) = std::thread::scope(|s| {
        let arch = s.spawn(|| architect_report(cx, since, now));
        let pms = s.spawn(|| live_sessions(cx).map(|names| pm_reports(cx, since, now, &names)));
        let db = s.spawn(|| dashboard_items(cx));
        let mcp = s.spawn(|| unread_mcp(cx));
        let lost = || crate::ilcron::Crash::new("RuntimeError", "a read thread panicked");
        (
            arch.join().unwrap_or_else(|_| Err(lost())),
            pms.join(),
            db.join().unwrap_or_else(|_| Err(lost())),
            mcp.join()
                .unwrap_or_else(|_| (Vec::new(), "mcp list failed (RuntimeError)".into())),
        )
    });
    let arch = arch?;
    let (db, db_err) = db?;
    let mut data = Json::Obj(vec![
        ("since".into(), fmt_min(since).into()),
        ("since_source".into(), label.into()),
        ("now".into(), fmt_min(now).into()),
        ("architect".into(), arch),
    ]);
    match pms {
        Ok(Ok(p)) => data.set("pms", Json::Arr(p)),
        Ok(Err(e)) => {
            data.set("pms", Json::Arr(Vec::new()));
            // #12290: a tmux that cannot run is named (the script lists no session).
            data.set(
                "pms_error",
                format!("tmux list-sessions failed ({})", e.class),
            );
        }
        Err(_) => {
            return Err(crate::ilcron::Crash::new("RuntimeError", "a read thread panicked").into());
        }
    }
    data.set("db", Json::Arr(db));
    data.set("db_error", db_err);
    data.set("mcp", Json::Arr(mcp.0));
    data.set("mcp_error", mcp.1);
    Ok(data)
}

/// The commands and paths of one run; `Err` is the refusal to print.
fn context<'a>(d: &Deps<'a>, repo: &Path) -> Result<Cx<'a>, Outcome> {
    let cmd = |name: &str, default: &[String]| {
        command_var(d.env, "hydrate", name, default).map_err(|e| done(String::new(), e, 1))
    };
    // #12290: the MCP reader has no Rust port; the default is the script beside the checkout's.
    let mcp_default = vec![
        "python3".to_owned(),
        repo.join("scripts")
            .join("architect-mcp.py")
            .to_string_lossy()
            .into_owned(),
    ];
    let var = |k: &str| (d.env)(k).filter(|v| !v.is_empty());
    let transcripts = var("INSTRUCTIONS_TRANSCRIPTS")
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|h| crate::self_ctx::projects_dir(Path::new(&h))));
    Ok(Cx {
        repo: repo.to_path_buf(),
        datg: cmd("DATG_CMD", &d.datg)?,
        dashboard: cmd("DASHBOARD_DB_CMD", &d.dashboard)?,
        mcp: cmd("ARCHITECT_MCP_CMD", &mcp_default)?,
        environ: d.environ,
        transcripts,
    })
}

/// `main(argv)`: see the module doc.
pub fn run(args: &[String], d: &Deps<'_>) -> Outcome {
    let check = |k: usize, v: &str| -> Result<(), String> {
        if k == 3 && crate::poller::pyfmt::py_int(v).is_none() {
            return Err(format!(
                "argument --max-lines: invalid int value: {}",
                crate::pystr::py_repr(v)
            ));
        }
        Ok(())
    };
    let a = match argparse::parse_checked(args, &OPTS, false, &check) {
        Parsed::Run(a) => a,
        Parsed::Help => return done(HELP_TEXT.into(), String::new(), 0),
        Parsed::Error(msg) => return done(String::new(), argparse::error(USAGE, PROG, &msg), 2),
    };
    let since = a.values[1].clone().unwrap_or_else(|| "auto".to_owned());
    let max_lines = a.values[3]
        .as_deref()
        .and_then(crate::poller::pyfmt::py_int)
        .unwrap_or(80);
    let Some(repo) = d.checkout else {
        // #12290: no checkout refuses (the script's REPO is its own parent directory).
        return crate::writers::no_checkout("hydrate", "");
    };
    let cx = match context(d, repo) {
        Ok(cx) => cx,
        Err(o) => return o,
    };
    match gather(&since, d.clock.now_unix(), &cx) {
        Ok(data) if a.flags[2] => done(format!("{}\n", data.dump_pretty()), String::new(), 0),
        Ok(data) => done(format!("{}\n", render(&data, max_lines)), String::new(), 0),
        Err(Fail::Value(e)) => done(String::new(), format!("hydrate: {e}\n"), 2),
        // #12290: an uncaught exception is one line, not a traceback.
        Err(Fail::Crash(c)) => done(
            String::new(),
            format!("hydrate: error: {}: {}\n", c.class, c.text),
            1,
        ),
    }
}
