//! Port of the Architect's `ledger_spec_check.py`, the drift-guard check for
//! SPEC-ARCHITECT-LEDGER (#12298).
//!
//! Why: the stable-script port moves the script's own checks to Rust (owner
//! ruling Q3) while the guards it runs, `test_ledger_spec.py` and the
//! changing `datg.py` and `il_dashboard_sync.py` it imports, stay Python.
//! The port is unwired: no binary, hook, poller step or rule reaches it.
//! What: [`run()`] parses `--spec` as argparse does, reads the invariant ids
//! from the spec ([`spec::spec_ids`]), takes the test names from Python's
//! unittest loader in a child `python3` ([`run::Session`]), sorts each name
//! into its invariant or the stale list ([`spec::test_id`]), has the child
//! run each invariant's tests as one suite, and prints `L-n ok`, `L-n FAIL:
//! <last traceback line, 160 code points>` or `L-n NO TEST` per id in
//! numeric order, one `STALE` line per stale name in loader order, and the
//! `N/M invariants ok` summary; exit 1 on any non-ok row or stale name.
//!
//! Script behaviour kept as it is, oddities included:
//! - the loader also yields the `test_` methods of a TestCase base the
//!   module imports by name, so an imported base's own tests are counted
//!   (and reported `STALE` when they name no invariant), once per class;
//! - any test whose name is not `test_L_<digits>_...` is `STALE`
//!   (`test_helper`, `test_L_1` with no `_` after the digits);
//! - a module that fails to import is one `STALE <module>` line, its
//!   invariants `NO TEST`, and no error text;
//! - a skipped test, an expected failure and an unexpected success all
//!   count `ok`; failures are listed before errors, so a group's detail
//!   comes from its first failure even when an error ran first;
//! - ids are Python `int()`s: `L-01` and `L-1` are one id, a non-ASCII
//!   decimal digit counts, and more than 4300 digits raises `ValueError`;
//! - the spec is read with universal newlines, so a lone `\r` starts a line;
//! - stdout the tests or the import write comes before every result line.
//!
//! Known gaps: an uncaught exception prints `<class>: <message>` (from the
//! child's own traceback when the import raises) instead of the script's
//! traceback, with the same exit code; the help text is the one argparse
//! prints with no terminal and `COLUMNS` unset; a test that reads stdin
//! sees end of file; a name or traceback holding a lone surrogate is a
//! protocol error; tests see `sys.argv` as the script path alone.
//!
//! Known difference: the script's help text names a private ledger task id;
//! the port prints `<task-id>` in its place, and the golden's `cli-help`
//! stdout carries the same token (`gen.py` replaces it when recording).
//! Test: `ledger_spec_golden_replays_against_the_port`,
//! `ledger_spec_golden_records_its_source` (tests/ledger_spec_parity.rs),
//! `ledger_spec_is_unreachable_from_live_entry_points`.

pub mod run;
pub mod spec;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use self::run::{Runner, Session};
use self::spec::{IntLimit, InvariantId, spec_ids, test_id};
use crate::argparse::{self, HELP, Opt};
use crate::pystr::{splitlines, strip};
use crate::spec_drift::py::read;

/// The spec the script reads by default, relative to the checkout.
pub const SPEC: &str = "docs/specs/SPEC-ARCHITECT-LEDGER.md";
/// The module the script loads by default.
pub const MODULE: &str = "test_ledger_spec";
/// The detail cut, in code points.
pub const DETAIL_MAX: usize = 160;

const OPTS: [Opt; 2] = [
    HELP,
    Opt {
        long: "--spec",
        short: None,
        value: true,
    },
];

/// What [`run()`] reads.
pub struct Context<'a> {
    /// argv after the program name.
    pub args: &'a [String],
    /// The program name argparse prints.
    pub prog: &'a str,
    /// The Architect checkout: `scripts/` goes first on `sys.path` and
    /// [`SPEC`] under it is the default spec.
    pub checkout: &'a Path,
    /// The module to load ([`MODULE`] for the script's behaviour).
    pub module: &'a str,
    /// The child's whole environment (`PATH` finds `python3`).
    pub env: &'a [(String, String)],
}

/// A finished run: the streams and the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Standard output bytes.
    pub stdout: Vec<u8>,
    /// Standard error bytes.
    pub stderr: Vec<u8>,
    /// The exit code.
    pub code: i32,
}

/// One invariant's verdict, as the script prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Every test of the invariant passed (or was skipped).
    Ok,
    /// A test failed or raised.
    Fail,
    /// No test names the invariant.
    NoTest,
}

impl Status {
    /// The word the script prints.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Fail => "FAIL",
            Self::NoTest => "NO TEST",
        }
    }
}

/// One `run()` row: the id, the verdict and the cut detail (empty unless FAIL).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The invariant number.
    pub id: InvariantId,
    /// The verdict.
    pub status: Status,
    /// The last traceback line of the first bad test, cut to [`DETAIL_MAX`].
    pub detail: String,
}

/// What `run()` returns, plus the streams the child wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// One row per spec id, in numeric order.
    pub rows: Vec<Row>,
    /// Names of tests that name no spec invariant, in loader order.
    pub stale: Vec<String>,
    /// What the import and the tests wrote to stdout.
    pub test_stdout: Vec<u8>,
    /// What the child wrote to stderr.
    pub test_stderr: Vec<u8>,
}

/// A failure that ends the run before the result lines.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LedgerSpecError {
    /// The spec could not be read (the script's `open()` raising).
    #[error("{class}: {msg}")]
    Spec {
        /// The Python exception class.
        class: String,
        /// Its message.
        msg: String,
    },
    /// An id past Python's `int()` digit limit.
    #[error("ValueError: {0}")]
    IntLimit(#[from] IntLimit),
    /// No `python3` on `PATH`.
    #[error("ledger_spec_check: no python3 on PATH")]
    NoPython,
    /// `python3` could not be started.
    #[error("{program}: cannot run: {msg}")]
    Spawn {
        /// The program.
        program: PathBuf,
        /// The I/O error text.
        msg: String,
    },
    /// The child's messages were not what the port sent it to write.
    #[error("ledger_spec_check: child protocol: {0}")]
    Protocol(String),
    /// The child raised (or the port reproduced a raise after the tests ran).
    #[error("ledger_spec_check: python3 exited {code}")]
    Crashed {
        /// The exit code.
        code: i32,
        /// What reached stdout before the raise.
        stdout: Vec<u8>,
        /// The child's stderr, plus the port's exception line if it raised.
        stderr: Vec<u8>,
    },
}

/// `bad[0][1].strip().splitlines()[-1][:160]`; `None` where Python raises `IndexError`.
fn cut_detail(traceback: &str) -> Option<String> {
    splitlines(strip(traceback))
        .last()
        .map(|l| l.chars().take(DETAIL_MAX).collect())
}

/// A raise after the child finished: its stdout kept, `line` added to stderr.
fn raised(stdout: Vec<u8>, mut stderr: Vec<u8>, line: &str) -> LedgerSpecError {
    stderr.extend_from_slice(format!("{line}\n").as_bytes());
    LedgerSpecError::Crashed {
        code: 1,
        stdout,
        stderr,
    }
}

/// Why: this is the script's `run(spec, module)`, the part the golden pins row by row.
/// What: see the module doc; the spec is read before the child starts, as
/// the script reads it before it loads the module.
/// Test: `ledger_spec_golden_replays_against_the_port`.
pub fn check(spec: &Path, runner: &Runner) -> Result<Report, LedgerSpecError> {
    let text = read(spec).map_err(|e| LedgerSpecError::Spec {
        class: e.class,
        msg: e.msg,
    })?;
    let ids = spec_ids(&text)?;
    let session = Session::load(runner)?;
    let mut by_id: BTreeMap<InvariantId, Vec<usize>> = BTreeMap::new();
    let mut stale = Vec::new();
    let mut limit = None;
    for (i, name) in session.names.iter().enumerate() {
        match test_id(name) {
            Ok(Some(n)) if ids.binary_search(&n).is_ok() => by_id.entry(n).or_default().push(i),
            Ok(_) => stale.push(name.clone()),
            Err(e) => {
                limit = Some(e);
                break;
            }
        }
    }
    if let Some(e) = limit {
        // #12298: the script raises while grouping, before any test runs.
        let done = session.finish(&[])?;
        return Err(raised(
            done.stdout,
            done.stderr,
            &LedgerSpecError::IntLimit(e).to_string(),
        ));
    }
    let groups: Vec<Vec<usize>> = ids.iter().filter_map(|n| by_id.get(n).cloned()).collect();
    let done = session.finish(&groups)?;
    let mut results = done.results.into_iter();
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        if !by_id.contains_key(&id) {
            rows.push(Row {
                id,
                status: Status::NoTest,
                detail: String::new(),
            });
            continue;
        }
        let bad = results
            .next()
            .ok_or_else(|| LedgerSpecError::Protocol("a group has no result".into()))?;
        let (status, detail) = match bad.first() {
            None => (Status::Ok, String::new()),
            Some(tb) => match cut_detail(tb) {
                Some(d) => (Status::Fail, d),
                None => {
                    return Err(raised(
                        done.stdout,
                        done.stderr,
                        "IndexError: list index out of range",
                    ));
                }
            },
        };
        rows.push(Row { id, status, detail });
    }
    Ok(Report {
        rows,
        stale,
        test_stdout: done.stdout,
        test_stderr: done.stderr,
    })
}

/// Why: the script's `main()` prints the rows, the stale names and the summary.
/// What: the result lines and the exit code (1 on any non-ok row or stale name).
/// Test: `ledger_spec_golden_replays_against_the_port`.
pub fn render(report: &Report) -> (String, i32) {
    let mut out = String::new();
    for r in &report.rows {
        out.push_str(&format!("L-{} {}", r.id, r.status.as_str()));
        if !r.detail.is_empty() {
            out.push_str(&format!(": {}", r.detail));
        }
        out.push('\n');
    }
    for name in &report.stale {
        out.push_str(&format!("STALE {name}: names no invariant in the spec\n"));
    }
    let bad = report
        .rows
        .iter()
        .filter(|r| r.status != Status::Ok)
        .count();
    let total = report.rows.len();
    out.push_str(&format!(
        "ledger_spec_check: {}/{total} invariants ok",
        total - bad
    ));
    if !report.stale.is_empty() {
        out.push_str(&format!(", {} stale test(s)", report.stale.len()));
    }
    out.push('\n');
    (out, i32::from(bad > 0 || !report.stale.is_empty()))
}

fn usage(prog: &str) -> String {
    argparse::usage(prog, "[-h] [--spec SPEC]")
}

/// The `-h` text: the docstring's first line wrapped at argparse's default
/// width, its task id replaced by `<task-id>` as `gen.py` records it.
fn help(prog: &str) -> String {
    format!(
        "{}\nledger_spec_check.py: run the drift guards of docs/specs/SPEC-ARCHITECT-\n\
         LEDGER.md and report by invariant id (<task-id>, stdlib only).\n\noptions:\n  \
         -h, --help   show this help message and exit\n  --spec SPEC\n",
        usage(prog)
    )
}

/// Why: one entry for a future command and for the replay, so the replayed
/// code is the code that would ship.
/// What: argparse, then [`check`] and [`render`]; a failure before the
/// result lines prints what reached stdout, its message on stderr, and
/// exits with the child's code (1 for the port's own failures).
/// Test: `ledger_spec_golden_replays_against_the_port`.
pub fn run(cx: &Context) -> Outcome {
    let outcome = |stdout: Vec<u8>, stderr: Vec<u8>, code: i32| Outcome {
        stdout,
        stderr,
        code,
    };
    let spec_path = match argparse::parse(cx.args, &OPTS, false) {
        argparse::Parsed::Run(a) => a.values[1]
            .clone()
            .map_or_else(|| cx.checkout.join(SPEC), PathBuf::from),
        argparse::Parsed::Help => return outcome(help(cx.prog).into_bytes(), Vec::new(), 0),
        argparse::Parsed::Error(msg) => {
            let text = argparse::error(&usage(cx.prog), cx.prog, &msg);
            return outcome(Vec::new(), text.into_bytes(), 2);
        }
    };
    let scripts = cx.checkout.join("scripts");
    let runner = Runner {
        scripts_dir: &scripts,
        module: cx.module,
        env: cx.env,
    };
    match check(&spec_path, &runner) {
        Ok(report) => {
            let (text, code) = render(&report);
            let mut stdout = report.test_stdout;
            stdout.extend_from_slice(text.as_bytes());
            outcome(stdout, report.test_stderr, code)
        }
        Err(LedgerSpecError::Crashed {
            code,
            stdout,
            stderr,
        }) => outcome(stdout, stderr, code),
        Err(e) => outcome(Vec::new(), format!("{e}\n").into_bytes(), 1),
    }
}
