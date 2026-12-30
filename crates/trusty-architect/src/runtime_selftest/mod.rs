//! `runtime_selftest.py`, the deterministic checks of the running Architect
//! system (#12087): one line per failure, exit 1 on any failure.
//!
//! Why: unit tests passed while the running system did nothing; these checks
//! exercise the real wiring. The poller reads the state file this writes and
//! raises one `selftest_fail` alert per failing set.
//! What: [`run`] is the script's command line (`--only a,b`, `--no-state`).
//! It runs the ten [`CHECKS`] in the script's order, prints one line per
//! failure and writes `inbox/selftest-state.json` through a `.tmp` file and a
//! rename. A check that raises, or panics, is a failure line, never a pass.
//! The port starts the script's children as [`Commands`]: the ported `datg`,
//! `dashboard-db` and dashboard sync, and `python3` for the two parts
//! that stay Python (`ilio.apply_block`, `ledger_spec_check.py`).
//!
//! Differences from the script, all stated here:
//! - the canary runs only with `--canary-root DIR`, on a checkout-shaped
//!   tree of stores under `DIR`, never the live ones (#13850); without it, or
//!   with a `DIR` that overlaps a live store, the canary is a failure line
//!   (see the `confine` module). Its item is deleted on every path, and a
//!   failed delete is a failure line (see the `canary` module);
//! - the poller check follows `local/meta/cutover.json` (see the `poller` module);
//! - the HTTP check does not follow a redirect and uses no proxy (see the `http` module).
//!
//! Test: `runtime_selftest_recordings_replay_clean_against_the_port`,
//! `shipped_runtime_selftest_reports_and_writes_state`, and the failure arms
//! in `tests/runtime_selftest_checks.rs`.

mod canary;
mod checks;
mod child;
mod confine;
mod http;
mod poller;

use std::any::Any;
use std::cell::RefCell;
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::argparse::{self, HELP, Opt, Parsed};
use crate::clock::Clock;
use crate::ilcron::Crash;
use crate::profiles::odict::{dict, text};
use crate::pyjson_load::PyValue;
use crate::writers::{Outcome, os_class, outcome};

const PROG: &str = "runtime_selftest.py";
const USAGE: &str = "usage: runtime_selftest.py [-h] [--only ONLY] [--no-state]\n";
// The script names a private ledger task id here; the port prints `<task-id>`, as `ledger_spec` does.
const HELP_TEXT: &str = "\nruntime_selftest.py: deterministic checks of the LIVE Architect system (<task-\nid>); one line per failure, exit 1 on any failure.\n\noptions:\n  -h, --help   show this help message and exit\n  --only ONLY\n  --no-state\n";
/// The option the port adds; it is taken out before the script's own parser.
const CANARY_ROOT: &str = "--canary-root";
/// `DEFAULT_INTERVAL`: the poll interval when the poller names none.
const DEFAULT_INTERVAL: i64 = 600;

const OPTS: [Opt; 3] = [
    HELP,
    Opt {
        long: "--only",
        short: None,
        value: true,
    },
    Opt {
        long: "--no-state",
        short: None,
        value: false,
    },
];

/// The programs the checks start; each is argv without the check's arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commands {
    /// `datg.py`.
    pub datg: Vec<String>,
    /// `dashboard-db.py`.
    pub dashboard_db: Vec<String>,
    /// `il_dashboard_sync.py`.
    pub sync: Vec<String>,
    /// The interpreter for `ilio.apply_block` and `ledger_spec_check.py`.
    pub python: String,
    /// The process list, `ps -axo command`.
    pub ps: Vec<String>,
}

/// How long each part may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// One `datg`, `dashboard-db`, sync, apply or `ps` child.
    pub child: Duration,
    /// One HTTP request, connect to headers.
    pub http: Duration,
    /// The ledger drift guards.
    pub guards: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            child: Duration::from_secs(120),
            http: Duration::from_secs(10),
            guards: Duration::from_secs(180),
        }
    }
}

/// What one run reads.
pub struct Options<'a> {
    /// The Architect checkout (the script's `ROOT`).
    pub checkout: &'a Path,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The clock, read once.
    pub clock: &'a dyn Clock,
    /// The programs the checks start.
    pub commands: Commands,
    /// The dashboard's address.
    pub http: SocketAddr,
    /// The time bounds.
    pub limits: Limits,
    /// The ledger's id prefix; the binary passes the dashboard sync's.
    pub prefix: &'a str,
}

/// The address the live dashboard listens on (`base_url`).
pub fn live_dashboard() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 7890))
}

/// `path` against this process's working directory: the children run in the
/// checkout, where a relative path would name another place.
fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

/// One run's context (`ctx_default`).
struct Cx<'a> {
    o: &'a Options<'a>,
    now: f64,
    inbox: PathBuf,
    il: PathBuf,
    dash_root: PathBuf,
    tasks_db: PathBuf,
    /// The directory the caller named for the canary's writes.
    canary_root: Option<PathBuf>,
    /// Environment every child gets while the canary runs (`confine::Confined`).
    child_env: RefCell<Vec<(&'static str, String)>>,
    /// What `ilio.apply_block` printed; it runs in the script's own process.
    out: RefCell<String>,
    err: RefCell<String>,
}

impl<'a> Cx<'a> {
    fn new(o: &'a Options<'a>, canary_root: Option<PathBuf>) -> Self {
        let set = |k: &str| {
            (o.env)(k)
                .filter(|v| !v.is_empty())
                .map(|v| absolute(v.into()))
        };
        let local = o.checkout.join("local");
        Self {
            o,
            now: o.clock.now_unix(),
            inbox: set("SUPERVISOR_INBOX_DIR").unwrap_or_else(|| o.checkout.join("inbox")),
            il: local.join("il"),
            dash_root: set("DASHBOARD_ROOT").unwrap_or_else(|| local.join("owner-queue")),
            tasks_db: local.join("cache").join("tasks.db"),
            canary_root,
            child_env: RefCell::new(Vec::new()),
            out: RefCell::new(String::new()),
            err: RefCell::new(String::new()),
        }
    }
}

/// `Ok(None)` is a pass, `Ok(Some(line))` a failure, `Err` what the check raised.
type Verdict = Result<Option<String>, Crash>;

/// One check of the running system.
type Check = fn(&Cx<'_>) -> Verdict;

/// The checks, in the script's order.
const CHECKS: [(&str, Check); 10] = [
    ("canary", canary::check),
    ("http", http::check),
    ("poller", poller::check),
    ("tasks_db", checks::tasks_db),
    ("sync", checks::sync),
    ("hooks", checks::hooks),
    ("inbox", checks::inbox),
    ("factory", checks::factory),
    ("events", checks::events),
    ("ledger_spec", checks::ledger_spec),
];

/// The text of a caught panic.
fn panic_text(p: &(dyn Any + Send)) -> &str {
    p.downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| p.downcast_ref::<&str>().copied())
        .unwrap_or("no message")
}

/// Why: a check that crashes must be a failure, never a pass.
/// What: the failure line of `check`, with a raise or a panic as
/// `<name>: check crashed: <type>: <text>`; `None` is a pass.
/// Test: `a_check_that_raises_or_panics_is_a_failure_line`.
fn guarded(name: &str, check: impl FnOnce() -> Verdict) -> Option<String> {
    match catch_unwind(AssertUnwindSafe(check)) {
        Ok(Ok(verdict)) => verdict,
        Ok(Err(e)) => Some(format!("{name}: check crashed: {e}")),
        Err(p) => Some(format!(
            "{name}: check crashed: panic: {}",
            panic_text(p.as_ref())
        )),
    }
}

/// `run_all(c, only)`: `(name, failure line)` for every failing check.
fn run_all(cx: &Cx<'_>, only: Option<&[&str]>) -> Vec<(&'static str, String)> {
    CHECKS
        .iter()
        .filter(|(name, _)| only.is_none_or(|o| o.contains(name)))
        .filter_map(|(name, check)| guarded(name, || check(cx)).map(|line| (*name, line)))
        .collect()
}

/// Why: the poller must never read half a state file.
/// What: `write_state(c, failures)`: `{ts, failures, lines}` as `json.dump`
/// writes it, to a `.tmp` file beside the target, then renamed over it.
/// Test: `the_state_file_is_replaced_whole_and_a_failed_write_exits_1`.
fn write_state(cx: &Cx<'_>, failures: &[(&str, String)]) -> Result<(), Crash> {
    let raise = |path: &Path, e: &std::io::Error| {
        let shown = crate::writers::errno_text(e, &path.to_string_lossy());
        Crash::new(os_class(e), shown)
    };
    let mut names: Vec<&str> = failures.iter().map(|(n, _)| *n).collect();
    names.sort_unstable();
    let list = |v: Vec<&str>| PyValue::List(v.into_iter().map(text).collect());
    let lines = failures.iter().map(|(_, l)| l.as_str()).collect();
    let doc = dict(vec![
        ("ts", PyValue::Float(cx.now)),
        ("failures", list(names)),
        ("lines", list(lines)),
    ]);
    std::fs::create_dir_all(&cx.inbox).map_err(|e| raise(&cx.inbox, &e))?;
    let (tmp, path) = (
        cx.inbox.join("selftest-state.json.tmp"),
        cx.inbox.join("selftest-state.json"),
    );
    std::fs::write(&tmp, crate::pyval::dumps(&doc, None, true)).map_err(|e| raise(&tmp, &e))?;
    std::fs::rename(&tmp, &path).map_err(|e| raise(&path, &e))
}

/// Takes every `--canary-root DIR` (or `--canary-root=DIR`) out of `args`;
/// the last one wins.
fn take_canary_root(args: &[String]) -> Result<(Vec<String>, Option<PathBuf>), String> {
    let (mut rest, mut root) = (Vec::new(), None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let value = if a == CANARY_ROOT {
            it.next().cloned()
        } else if let Some(v) = a
            .strip_prefix(CANARY_ROOT)
            .and_then(|v| v.strip_prefix('='))
        {
            Some(v.to_owned())
        } else {
            rest.push(a.clone());
            continue;
        };
        match value.filter(|v| !v.is_empty() && !v.starts_with("--")) {
            Some(v) => root = Some(PathBuf::from(v)),
            None => return Err(format!("argument {CANARY_ROOT}: expected one argument")),
        }
    }
    Ok((rest, root))
}

/// Why: one entry for the shipped verb and the replay, so the replayed code
/// is the code that ships.
/// What: `main(argv)`: see the module doc. A state file that cannot be
/// written ends the run with exit 1 and the error's last traceback line.
/// Test: `runtime_selftest_recordings_replay_clean_against_the_port`,
/// `only_and_no_state_write_no_state_file`.
pub fn run(args: &[String], o: &Options<'_>) -> Outcome {
    let usage_error = |m: &str| outcome(String::new(), argparse::error(USAGE, PROG, m), 2);
    let (args, canary_root) = match take_canary_root(args) {
        Ok(v) => v,
        Err(m) => return usage_error(&m),
    };
    let a = match argparse::parse(&args, &OPTS, false) {
        Parsed::Run(a) => a,
        Parsed::Help => return outcome(format!("{USAGE}{HELP_TEXT}"), String::new(), 0),
        Parsed::Error(m) => return usage_error(&m),
    };
    let cx = Cx::new(o, canary_root);
    // `--only ""` is no `--only`, as in the script.
    let only: Option<Vec<&str>> = a.values[1]
        .as_deref()
        .filter(|v| !v.is_empty())
        .map(|v| v.split(',').collect());
    let fails = run_all(&cx, only.as_deref());
    let mut stdout = cx.out.take();
    for (_, line) in &fails {
        stdout.push_str(line);
        stdout.push('\n');
    }
    let mut stderr = cx.err.take();
    if !a.flags[2]
        && only.is_none()
        && let Err(e) = write_state(&cx, &fails)
    {
        stderr.push_str(&format!("{e}\n"));
        return outcome(stdout, stderr, 1);
    }
    if fails.is_empty() {
        stdout.push_str(&format!("runtime_selftest: {} checks ok\n", CHECKS.len()));
    }
    outcome(stdout, stderr, i32::from(!fails.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_that_raises_or_panics_is_a_failure_line() {
        assert_eq!(guarded("http", || Ok(None)), None);
        assert_eq!(
            guarded("http", || Err(Crash::new("ValueError", "bad"))).as_deref(),
            Some("http: check crashed: ValueError: bad")
        );
        assert_eq!(
            guarded("http", || panic!("boom {}", 1)).as_deref(),
            Some("http: check crashed: panic: boom 1")
        );
    }

    #[test]
    fn the_canary_root_option_is_taken_out_before_the_script_parser() {
        let argv = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let took = take_canary_root(&argv(&["--only", "http", "--canary-root", "/a"]));
        assert_eq!(
            took,
            Ok((argv(&["--only", "http"]), Some(PathBuf::from("/a"))))
        );
        let eq = take_canary_root(&argv(&["--canary-root=/a", "--canary-root=/b"]));
        assert_eq!(eq, Ok((Vec::new(), Some(PathBuf::from("/b")))));
        for bad in [
            &["--canary-root"][..],
            &["--canary-root="],
            &["--canary-root", "--no-state"],
        ] {
            assert_eq!(
                take_canary_root(&argv(bad)),
                Err("argument --canary-root: expected one argument".to_owned())
            );
        }
    }
}
