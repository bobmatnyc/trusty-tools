//! `usage.py`'s command line, `main` (#12030 P3c3).
//!
//! Why: `summary`, `plan`, `sample`, `ingest` and `invalidate` are the
//! script's contract with the operator and with `usage-probe.sh`; the port
//! must print the same text, write the same ledger bytes and exit with the
//! same code.
//! What: [`run`] parses argv as the script's argparse does (`prog`
//! `usage.py`), then dispatches over the ported functions: `summary` /
//! `plan` print [`format_summary`] / [`format_plan`] for the logged-in
//! account (else the newest row's); `sample` records the statusline cache;
//! `ingest` parses a `/usage` capture from stdin and records it forced,
//! refusing an account label that is not an email address; `invalidate`
//! runs [`invalidate_row`]. A record is printed as `json.dumps` with
//! `ensure_ascii=True`; the ledger line keeps `ensure_ascii=False`.
//! Fail-Open Check: a failed read, lock, append or rewrite ends the run with
//! exit 1 and the error's last line on stderr; nothing is printed to stdout,
//! so no record and no `invalidated` count is reported for a write that did
//! not happen.
//! Divergence: an uncaught error prints only the traceback's last line (the
//! script prints the whole traceback); past an `OSError` the message after
//! the class is the port's own.
//! Test: `cli_matches_python_goldens` (`tests/parity_usage_writers.rs`),
//! `test_ingest_refuses_non_email_account_label` (`tests/usage_ported.rs`).

use std::io::Read;

use super::UsagePaths;
use super::capture::parse_usage_capture;
use super::format::{format_plan, format_summary};
use super::invalidate::invalidate_row;
use super::ledger::{detect_account, read_ledger};
use super::plan::plan;
use super::record::{Outcome as Recorded, record_outcome, refusal_text, sample_outcome};
use super::utc::UtcTime;
use crate::argparse::{HELP, Opt};
use crate::argparse_sub::{self, Cli, Cmd, Sub};
use crate::error::UsageError;
use crate::pyjson::to_python_json;
use crate::pystr::{is_space, py_repr};
use crate::writers::{Outcome, os_error, outcome, universal_newlines};

const TOP_USAGE: &str = "usage: usage.py [-h] {summary,plan,sample,ingest,invalidate} ...\n";
const TOP_HELP: &str = "usage: usage.py [-h] {summary,plan,sample,ingest,invalidate} ...

Claude account usage ledger.

positional arguments:
  {summary,plan,sample,ingest,invalidate}
    summary             per-account table, burn rate, projection
    plan                cutover recommendation and weekly runway
    sample              record one sample from the statusline cache
    ingest              parse a /usage capture on stdin into the ledger
    invalidate          mark a ledger row invalid, keeping it with a reason

options:
  -h, --help            show this help message and exit
";

const fn opt(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}

const fn bare(name: &'static str, usage: &'static str, help: &'static str) -> Sub {
    Sub {
        name,
        opts: &[HELP],
        pos: &[],
        usage,
        help,
    }
}

const INGEST_OPTS: [Opt; 3] = [HELP, opt("--source"), opt("--account")];
const INVALIDATE_OPTS: [Opt; 4] = [HELP, opt("--ts"), opt("--account"), opt("--reason")];
const INVALIDATE_USAGE: &str =
    "usage: usage.py invalidate [-h] --ts TS --account ACCOUNT --reason REASON\n";
const INGEST_USAGE: &str = "usage: usage.py ingest [-h] [--source SOURCE] [--account ACCOUNT]\n";

const SUBS: [Sub; 5] = [
    bare(
        "summary",
        "usage: usage.py summary [-h]\n",
        "usage: usage.py summary [-h]\n\noptions:\n  -h, --help  show this help message and exit\n",
    ),
    bare(
        "plan",
        "usage: usage.py plan [-h]\n",
        "usage: usage.py plan [-h]\n\noptions:\n  -h, --help  show this help message and exit\n",
    ),
    bare(
        "sample",
        "usage: usage.py sample [-h]\n",
        "usage: usage.py sample [-h]\n\noptions:\n  -h, --help  show this help message and exit\n",
    ),
    Sub {
        name: "ingest",
        opts: &INGEST_OPTS,
        pos: &[],
        usage: INGEST_USAGE,
        help: "usage: usage.py ingest [-h] [--source SOURCE] [--account ACCOUNT]\n\noptions:\n  \
               -h, --help         show this help message and exit\n  --source SOURCE\n  \
               --account ACCOUNT\n",
    },
    Sub {
        name: "invalidate",
        opts: &INVALIDATE_OPTS,
        pos: &[],
        usage: INVALIDATE_USAGE,
        help: "usage: usage.py invalidate [-h] --ts TS --account ACCOUNT --reason REASON\n\n\
               options:\n  -h, --help         show this help message and exit\n  --ts TS\n  \
               --account ACCOUNT\n  --reason REASON\n",
    },
];

const CLI: Cli = Cli {
    prog: "usage.py",
    usage: TOP_USAGE,
    help: TOP_HELP,
    top: &[HELP],
    dest: "cmd",
    names: &["summary", "plan", "sample", "ingest", "invalidate"],
    required: true,
    subs: &SUBS,
};

/// `invalidate`'s three options are `required=True`.
fn required(cmd: usize) -> &'static [usize] {
    if cmd == 4 { &[1, 2, 3] } else { &[] }
}

/// `EMAIL_RE.match(label)`, `^[^@\s]+@[^@\s]+\.[^@\s]+$` with Python's `\s`
/// and its `$`, which also matches before one final `\n`.
///
/// Why: a row-number label (`acct6`) reached the dashboard as a fake account
/// (Architect `EMAIL_RE`).
/// What: one `@`, a non-empty local part, and a domain holding a `.` that is
/// neither its first nor its last character; no whitespace anywhere.
/// Test: `cli_matches_python_goldens` (the `ingest_*_account` cases).
pub fn is_email(label: &str) -> bool {
    let label = label.strip_suffix('\n').unwrap_or(label);
    if label.chars().any(is_space) {
        return false;
    }
    let Some((local, domain)) = label.split_once('@') else {
        return false;
    };
    let chars: Vec<char> = domain.chars().collect();
    let n = chars.len();
    !local.is_empty() && !domain.contains('@') && n >= 3 && chars[1..n - 1].contains(&'.')
}

/// The traceback's last line for `e`.
fn last_line(e: &UsageError) -> String {
    match e {
        UsageError::Io { path, source, .. } => os_error(source, &path.to_string_lossy()),
        other => other.to_string(),
    }
}

fn stdin_text(stdin: &mut dyn Read) -> Result<String, UsageError> {
    let mut bytes = Vec::new();
    let io = |source| UsageError::Io {
        what: "read",
        path: "<stdin>".into(),
        source,
    };
    stdin.read_to_end(&mut bytes).map_err(io)?;
    let text = String::from_utf8(bytes).map_err(|_| UsageError::NotUtf8("<stdin>".into()))?;
    Ok(universal_newlines(text))
}

fn record_json<T: serde::Serialize>(rec: &T) -> Result<String, UsageError> {
    let mut line = to_python_json(rec, true).map_err(|e| UsageError::Io {
        what: "encode",
        path: "<stdout>".into(),
        source: e.into(),
    })?;
    line.push('\n');
    Ok(line)
}

/// `ingest`: the record printed, or the refusal on stderr with exit 1.
fn ingest(
    source: &str,
    account: Option<&str>,
    stdin: &mut dyn Read,
    paths: &UsagePaths,
    now: UtcTime,
) -> Result<Outcome, UsageError> {
    let account = account
        .filter(|a| !a.is_empty())
        .map(str::to_owned)
        .or_else(|| detect_account(&paths.claude_json));
    let data = parse_usage_capture(&stdin_text(stdin)?, now)?;
    let (Some(account), Some(data)) = (account, data) else {
        let msg = "ingest: no account or no /usage figures found\n";
        return Ok(outcome(String::new(), msg.to_owned(), 1));
    };
    if !is_email(&account) {
        let msg = format!(
            "ingest: --account {} is not an email address; label readings by email, never a row number\n",
            py_repr(&account)
        );
        return Ok(outcome(String::new(), msg, 1));
    }
    let rows = read_ledger(&paths.ledger)?;
    Ok(
        match record_outcome(&paths.ledger, &account, source, now, &data, &rows, true)? {
            Recorded::Written(rec) => outcome(record_json(&rec)?, String::new(), 0),
            Recorded::Refused(prev) => {
                let line = refusal_text(source, &account, &data, &prev) + "\n";
                outcome(String::new(), line, 1)
            }
            Recorded::Unchanged => outcome(String::new(), String::new(), 1),
        },
    )
}

fn dispatch(
    cmd: usize,
    values: &[Option<String>],
    stdin: &mut dyn Read,
    paths: &UsagePaths,
    now: UtcTime,
) -> Result<Outcome, UsageError> {
    let value = |i: usize| values.get(i).cloned().flatten();
    match cmd {
        4 => {
            let (ts, account, reason) = (value(1), value(2), value(3));
            let (ts, account, reason) = (
                ts.unwrap_or_default(),
                account.unwrap_or_default(),
                reason.unwrap_or_default(),
            );
            let n = invalidate_row(&paths.ledger, &ts, &account, &reason)?;
            let text = format!("invalidated {n} row(s)\n");
            Ok(outcome(text, String::new(), i32::from(n == 0)))
        }
        2 => {
            let (rec, refused) = sample_outcome(paths, now, None)?;
            let stderr = refused.map(|l| l + "\n").unwrap_or_default();
            Ok(match rec {
                Some(rec) => outcome(record_json(&rec)?, stderr, 0),
                None => {
                    let msg = "no sample (no fresh statusline cache for this account)\n";
                    outcome(msg.to_owned(), stderr, 1)
                }
            })
        }
        3 => {
            let source = value(1).unwrap_or_else(|| "usage-cmd".to_owned());
            ingest(&source, value(2).as_deref(), stdin, paths, now)
        }
        _ => {
            let rows = read_ledger(&paths.ledger)?;
            let current = detect_account(&paths.claude_json)
                .or_else(|| rows.last().map(|r| r.account.clone()));
            let mut text = if cmd == 0 {
                format_summary(&rows, now, current.as_deref())?
            } else {
                format_plan(&plan(&rows, now, current.as_deref())?)?
            };
            text.push('\n');
            Ok(outcome(text, String::new(), 0))
        }
    }
}

/// `main(argv)` with `now_utc()` as `now`.
///
/// Why: the drop-in for `usage.py`'s command line (#12030 P3c3).
/// What: see the module doc. argparse errors exit 2 and `-h` exits 0, with
/// argparse's text; an error after parsing exits 1 with nothing on stdout.
/// Test: `cli_matches_python_goldens`, `cli_write_failures_report_nothing_written`.
pub fn run(args: &[String], stdin: &mut dyn Read, paths: &UsagePaths, now: UtcTime) -> Outcome {
    let check = |_: usize, _: usize, _: &str| Ok(());
    let (parsed, _) = argparse_sub::parse_top_required(&CLI, args, &check, &required);
    let (cmd, args) = match parsed {
        Cmd::Run(i, a) => (i, a),
        Cmd::Help(text) => return outcome(text.to_owned(), String::new(), 0),
        Cmd::Error(e) => return outcome(String::new(), e, 2),
        Cmd::None => return outcome(String::new(), String::new(), 0),
    };
    match dispatch(cmd, &args.values, stdin, paths, now) {
        Ok(out) => out,
        Err(e) => outcome(String::new(), last_line(&e) + "\n", 1),
    }
}
