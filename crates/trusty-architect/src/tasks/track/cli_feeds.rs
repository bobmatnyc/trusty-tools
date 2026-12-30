//! The command lines of `dashboard_feed.py` and `board_feed.py`, as
//! `trusty-architect-tasks dashboard-feed` and `board-feed` (#12299 W4b slice 5).
//!
//! Why: the poller runs both scripts as subprocesses every cycle; each verb
//! takes the script's arguments and prints its output with its exit code,
//! so the poller cutover swaps one path. #12032 groups both with the task
//! scripts, so they share this binary.
//! What: [`run`] parses argv as argparse does and calls the view ports
//! (`dashboard::views::{feed, feed_store, board}`). Without live mode every
//! write goes to the trial store: the defaults of `--out`, `--state`
//! and `--store-root` sit under `<checkout>/local/cache/shadow/`, and a value
//! outside it is refused with exit 2 (#12292 item 3). Live mode is on only
//! while [`LIVE_ENV`] is exactly `1`; the defaults are then the scripts' own
//! paths and any path is taken, as the scripts do (#14224). `dashboard-feed`
//! writes the `accounts` documents, `board-feed` the `board` field of the
//! `sessions` documents. The token watcher's state, the hourly rollup, the
//! usage ledger, the session registry, the live tmux names and the
//! transcripts are read only. `board-feed` makes no gh call while the GitHub
//! cooldown stamp is in force. The boards come from the rig table's `boards`
//! key, never a constant. A `dashboard-feed` exception the script lets
//! escape prints `dashboard_feed: <Class>: <message>` (exit 1), the last
//! line of its traceback; `board-feed` prints `board_feed: ERROR ...` and
//! exits 0, as the script's `main` does. In live mode a board table that is
//! missing, does not load or lists no boards ends `board-feed` with exit 1
//! before any gh call or write; the script holds its table in its code.
//! Known gap: the store stamps every write with the run's start time.
//! Test: `cli_feeds_write_only_under_the_shadow_dir`,
//! `cli_feeds_refuse_a_live_path` (tests/tasks_feeds_cli.rs), the replay
//! recordings in tests/replay_feeds.rs, and
//! `live_dashboard_feed_replays_the_python_recordings_on_the_live_paths`
//! (tests/feeds_live_14224.rs).
// #12299: W4b slice 5, the feed entry points.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use super::cli::{CLAUDE_CONFIG_REL, Deps, config_base};
use super::shadow::ShadowRoot;
use crate::architect_config::{ConfigError, Rig, load_rig};
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::dashboard::views::board::{self, BoardOut, BoardRun};
use crate::dashboard::views::board_gh::SystemGh;
use crate::dashboard::views::feed::{FeedInputs, build_feed};
use crate::dashboard::views::feed_store::{FeedStore, latest_accounts, write_accounts, write_feed};
use crate::dashboard::views::{ViewsError, load_json};
use crate::gh_limit;
use crate::process::run_bounded;
use crate::pyjson_load::PyValue;
use crate::writers::{Outcome, outcome};
use crate::{Clock, FakeClock};

/// The one switch of live mode: on when its value is exactly `1`.
// #14224: unset, empty or any other value is off, so a typo never goes live.
const LIVE_ENV: &str = "TRUSTY_ARCHITECT_FEEDS_LIVE";

/// `token_watch.live_tmux_sessions`'s `timeout=3`.
const TMUX_TIMEOUT: Duration = Duration::from_secs(3);

fn live_mode(deps: &Deps<'_>) -> bool {
    (deps.env)(LIVE_ENV).as_deref() == Some("1")
}

/// `token_watch.INBOX`: `SUPERVISOR_INBOX_DIR`, else `<checkout>/inbox`.
fn inbox_of(checkout: &Path, deps: &Deps<'_>) -> PathBuf {
    (deps.env)("SUPERVISOR_INBOX_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| checkout.join("inbox"), PathBuf::from)
}

/// `token_watch.live_tmux_sessions()`: empty when tmux cannot be asked.
// #14224: the script's exact command line (`SystemTmux` adds `-u`), so a recorded call replays.
fn live_tmux() -> Vec<String> {
    let mut cmd = Command::new("tmux");
    cmd.args(["list-sessions", "-F", "#{session_name}"]);
    match run_bounded(cmd, TMUX_TIMEOUT) {
        Ok(done) if done.status.success() => String::from_utf8_lossy(&done.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

const fn opt(long: &'static str, value: bool) -> Opt {
    Opt {
        long,
        short: None,
        value,
    }
}

const FEED_OPTS: [Opt; 5] = [
    HELP,
    opt("--out", true),
    opt("--ledger", true),
    opt("--store-root", true),
    opt("--live", true),
];
const BOARD_OPTS: [Opt; 5] = [
    HELP,
    opt("--dry-run", false),
    opt("--force", false),
    opt("--state", true),
    opt("--store-root", true),
];

const FEED_USAGE: &str = "usage: dashboard_feed.py [-h] [--out OUT] [--ledger LEDGER]\n                         [--store-root STORE_ROOT] [--live LIVE]\n";
const FEED_HELP: &str = "\ndashboard_feed.py: per-session agent and token usage feed for the dashboard\n(stdlib only).\n\noptions:\n  -h, --help            show this help message and exit\n  --out OUT\n  --ledger LEDGER\n  --store-root STORE_ROOT\n  --live LIVE           JSON file of per-session live state from fleet-poll.py\n";
const BOARD_USAGE: &str = "usage: board_feed.py [-h] [--dry-run] [--force] [--state STATE]\n                     [--store-root STORE_ROOT]\n";
const BOARD_HELP: &str = "\nboard_feed.py: GitHub Project board counts and recent moves on the dashboard\nsession rows (stdlib + gh).\n\noptions:\n  -h, --help            show this help message and exit\n  --dry-run             print computed counts; write nothing\n  --force               ignore the cadence gate\n  --state STATE\n  --store-root STORE_ROOT\n";

/// Why: the `dashboard-feed` and `board-feed` verbs.
/// What: see the module doc.
/// Test: `cli_feeds_write_only_under_the_shadow_dir`.
pub(super) fn run(
    verb: &str,
    args: &[String],
    checkout: &Path,
    shadow: &ShadowRoot,
    deps: &mut Deps<'_>,
) -> Outcome {
    let (opts, usage, help, prog) = if verb == "dashboard-feed" {
        (&FEED_OPTS, FEED_USAGE, FEED_HELP, "dashboard_feed.py")
    } else {
        (&BOARD_OPTS, BOARD_USAGE, BOARD_HELP, "board_feed.py")
    };
    let a = match argparse::parse(args, opts, false) {
        Parsed::Run(a) => a,
        Parsed::Help => return outcome(format!("{usage}{help}"), String::new(), 0),
        Parsed::Error(msg) => return outcome(String::new(), argparse::error(usage, prog, &msg), 2),
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| checkout.to_path_buf());
    let path_of = |i: usize, default: PathBuf| a.values[i].clone().map_or(default, PathBuf::from);
    let live = live_mode(deps);
    // #14224: in live mode the defaults are `ds.DEFAULT_ROOT`, `OUT_PATH` and `STATE_PATH`.
    let (d_store, d_feed, d_state) = if live {
        (
            checkout.join("local").join("owner-queue"),
            inbox_of(checkout, deps).join("dashboard-feed.json"),
            checkout.join("inbox").join("board-feed-state.json"),
        )
    } else {
        (
            shadow.owner_queue(),
            shadow.dashboard_feed(),
            shadow.board_feed_state(),
        )
    };
    let store_root = path_of(4 - usize::from(verb == "dashboard-feed"), d_store);
    let out = if verb == "dashboard-feed" {
        path_of(1, d_feed)
    } else {
        path_of(3, d_state)
    };
    for (opt, p) in [
        (
            if verb == "dashboard-feed" {
                "--out"
            } else {
                "--state"
            },
            &out,
        ),
        ("--store-root", &store_root),
    ] {
        if !live && !under(shadow.dir(), &cwd.join(p)) {
            // #12292 item 3: no writer reaches a live store before the poller flip.
            let msg = format!(
                "{}: refusing {opt} {}: writes go only to {} until the poller flip\n",
                prog.trim_end_matches(".py"),
                p.display(),
                shadow.dir().display()
            );
            return outcome(String::new(), msg, 2);
        }
    }
    let now = deps.clock.now_unix();
    let schema_dir = checkout.join("schemas").join("dashboard");
    let root_s = store_root.to_string_lossy().into_owned();
    let env = deps.env;
    let open = |actor: Option<&str>| {
        let clock: Arc<dyn Clock + Send + Sync> = Arc::new(FakeClock::new(now));
        FeedStore::open(&root_s, actor, env, &cwd, schema_dir.clone(), clock)
    };
    if verb == "dashboard-feed" {
        let ledger = path_of(2, checkout.join("local/usage/ledger.jsonl"));
        let paths = FeedPaths {
            out: &out,
            ledger: &ledger,
            live: a.values[4].as_deref(),
        };
        dashboard_feed(&paths, checkout, now, deps, &open)
    } else {
        let rig = load_rig(checkout, env);
        // #14224: stricter than the script, whose table is in its code and cannot be missing.
        let problem = match &rig {
            Err(e) => Some(e.to_string()),
            Ok(t) if t.boards.is_empty() => {
                Some(format!("{}: missing, or it lists no boards", t.path))
            }
            Ok(_) => None,
        };
        if let Some(p) = problem.filter(|_| live) {
            let msg = format!("board_feed: {p}; live mode needs a board table\n");
            return outcome(String::new(), msg, 1);
        }
        // #14224: `gh_limit.skip_line`: no gh call while the cooldown stamp is in force.
        let stamp = gh_limit::stamp_path(checkout, env);
        match gh_limit::skip_line("board_feed", now, &stamp) {
            Ok(None) => board_feed(a.flags[1], a.flags[2], &out, rig, now, deps, &open),
            Ok(Some(held)) => outcome(format!("{held}\n"), String::new(), 0),
            Err(e) => outcome(String::new(), format!("board_feed: {e}\n"), 1),
        }
    }
}

/// `p` with its deepest existing ancestor resolved; `None` for a `..` in
/// the part that does not exist yet.
fn resolve(p: &Path) -> Option<PathBuf> {
    let mut rest = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(mut c) = std::fs::canonicalize(&cur) {
            c.extend(rest.iter().rev());
            return Some(c);
        }
        let name = cur.file_name()?.to_owned();
        rest.push(name);
        cur = cur.parent()?.to_path_buf();
    }
}

/// True when `p` (absolute) sits strictly inside `dir`; creates nothing.
fn under(dir: &Path, p: &Path) -> bool {
    match (resolve(dir), resolve(p)) {
        (Some(d), Some(x)) => x != d && x.starts_with(&d),
        _ => false,
    }
}

/// The paths `dashboard-feed` writes and reads by argument.
struct FeedPaths<'a> {
    out: &'a Path,
    ledger: &'a Path,
    live: Option<&'a str>,
}

/// `dashboard_feed.main`.
fn dashboard_feed(
    p: &FeedPaths<'_>,
    checkout: &Path,
    now: f64,
    deps: &Deps<'_>,
    open: &dyn Fn(Option<&str>) -> Result<FeedStore, ViewsError>,
) -> Outcome {
    let (mut stdout, mut stderr) = (String::new(), String::new());
    let crash = |stdout: String, stderr: String, e: &dyn std::fmt::Display| {
        outcome(stdout, format!("{stderr}dashboard_feed: {e}\n"), 1)
    };
    let live = p
        .live
        .filter(|f| !f.is_empty())
        .and_then(|f| match load_json(f) {
            Ok(v) => Some(crate::pyval::dumps(&v, None, false)),
            Err(e) => {
                stderr.push_str(&format!(
                    "dashboard_feed: live file unreadable ({}); live_state unknown\n",
                    e.message
                ));
                None
            }
        });
    let env = |k: &str| (deps.env)(k).filter(|v| !v.is_empty());
    let base = match env("TRANSCRIPT_BASE") {
        Some(b) => b,
        None => match config_base(deps) {
            Ok(d) => d
                .join(CLAUDE_CONFIG_REL)
                .join("projects")
                .to_string_lossy()
                .into_owned(),
            Err(e) => return crash(stdout, stderr, &e),
        },
    };
    let sessions = match env("SESSIONS_DIR") {
        Some(s) => PathBuf::from(s),
        None => match config_base(deps) {
            Ok(d) => d.join(CLAUDE_CONFIG_REL).join("sessions"),
            Err(e) => return crash(stdout, stderr, &e),
        },
    };
    let inbox = inbox_of(checkout, deps);
    let mut bases = vec![base];
    if let Some(home) = deps.home.as_deref() {
        bases.push(
            home.join(".claude")
                .join("projects")
                .to_string_lossy()
                .into_owned(),
        );
    }
    let inp = FeedInputs {
        now,
        bases,
        // #14224: a registry name cut at 23 characters is restored from live tmux.
        names: crate::poller::token::session_names(&sessions, &live_tmux())
            .into_iter()
            .collect(),
        state_path: inbox
            .join("token-watch-state.json")
            .to_string_lossy()
            .into_owned(),
        hourly_path: checkout
            .join("local/usage/token-hourly.jsonl")
            .to_string_lossy()
            .into_owned(),
        live,
    };
    let out_s = p.out.to_string_lossy().into_owned();
    let feed = match build_feed(&inp).and_then(|f| write_feed(&f, &out_s).map(|()| f)) {
        Ok(f) => f,
        Err(e) => return crash(stdout, stderr, &e),
    };
    let accounts = match latest_accounts(&p.ledger.to_string_lossy()) {
        Ok(a) => Ok(a),
        Err(e) if e.class == "UnicodeDecodeError" => return crash(stdout, stderr, &e),
        Err(e) => Err(e.message),
    };
    let written = accounts.and_then(|acc| {
        let mut st = open(Some("poller")).map_err(|e| e.message)?;
        let r = write_accounts(&mut st, &acc).map_err(|e| e.to_string());
        stderr.push_str(&st.take_stderr());
        r
    });
    match written {
        Ok(w) if !w.is_empty() => {
            let mut w = w;
            w.sort();
            stdout.push_str(&format!(
                "dashboard_feed: accounts written: {}\n",
                w.join(", ")
            ));
        }
        Ok(_) => {}
        Err(e) => stderr.push_str(&format!("dashboard_feed: accounts not written ({e})\n")),
    }
    let n = match crate::pyval::get(&feed, "sessions") {
        Some(PyValue::Dict(s)) => s.len(),
        _ => 0,
    };
    let fleet = crate::pyval::get(&feed, "fleet")
        .cloned()
        .unwrap_or(PyValue::Null);
    stdout.push_str(&format!(
        "dashboard_feed: {n} sessions -> {} fleet={}\n",
        p.out.display(),
        crate::pyval::dumps(&fleet, None, true)
    ));
    outcome(stdout, stderr, 0)
}

/// `board_feed.main`.
fn board_feed(
    dry_run: bool,
    force: bool,
    state: &Path,
    rig: Result<Rig, ConfigError>,
    now: f64,
    deps: &Deps<'_>,
    open: &dyn Fn(Option<&str>) -> Result<FeedStore, ViewsError>,
) -> Outcome {
    let mut log = String::new();
    let boards = match rig {
        Ok(rig) => rig.boards,
        Err(e) => {
            return outcome(
                format!("board_feed: ERROR ConfigError: {e}\n"),
                String::new(),
                0,
            );
        }
    };
    let gh = SystemGh {
        home: deps.home.clone().unwrap_or_default(),
    };
    let state_path = state.to_string_lossy();
    let r = BoardRun {
        now,
        state_path: &state_path,
        boards: &boards,
        force,
        dry_run,
        user_state: None,
        floor: board::BUDGET_FLOOR,
        gh: &gh,
        open,
        last_cost: std::cell::Cell::new(0),
    };
    let res = board::run(&r, &mut log);
    let res = match res {
        Ok(o) => o,
        Err(e) => {
            log.push_str(&format!("board_feed: ERROR {e}\n"));
            return outcome(log, String::new(), 0);
        }
    };
    if !res.ran {
        return outcome(log, res.stderr, 0);
    }
    for (k, c) in res.counts() {
        log.push_str(&format!("board_feed: {k} {c}\n"));
    }
    if r.last_cost.get() != 0 {
        log.push_str(&format!(
            "board_feed: GraphQL cost of last board {}\n",
            r.last_cost.get()
        ));
    }
    if !(res.wrote.is_empty() && res.conflicts.is_empty() && res.errors.is_empty()) {
        log.push_str(&format!(
            "board_feed: wrote={} conflicts={} errors={}\n",
            BoardOut::repr_list(&res.wrote),
            BoardOut::repr_list(&res.conflicts),
            BoardOut::repr_list(&res.errors)
        ));
    }
    outcome(log, res.stderr, 0)
}
