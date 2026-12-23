//! `share_requests.py`'s command line: `list | done <id> --url U --ext-id E | fail <id> --error T`.
//!
//! Why: the Architect closes queued shares by hand with this command; the
//! Rust binary must take the same arguments and print the same lines.
//! What: [`run`] parses argv as Python 3.14 argparse does (usage on stderr,
//! exit 2), then `list` prints one line per queued request, `done` and
//! `fail` close one and print one line. A `KeyError` or `ValueError` prints
//! `share_requests: <text>` and exits 1, keeping what was already printed.
//! Known gap: any other failure (a file that cannot be written) prints
//! `share_requests: <error>` and exits 1 where the script prints a traceback.
//! Test: `share_requests_cli_matches_python_goldens`.

use std::path::PathBuf;

use super::ShareError;
use super::requests::{done, fail, queued};
use crate::argparse::{Args, HELP, Nargs, Opt, Pos};
use crate::argparse_sub::{self, Cli, Cmd, Sub};
use crate::pyval::{get, py_str, truthy};
use crate::spec_drift::Outcome;

/// What the caller supplies besides argv.
pub struct Options<'a> {
    /// The inbox holding `share-requests.jsonl` ([`super::requests::inbox_dir`]).
    pub inbox: PathBuf,
    /// The share log `done` appends to ([`super::requests::log_path`]).
    pub log: PathBuf,
    /// `_now()`: the UTC time as `%Y-%m-%dT%H:%M:%SZ`.
    pub now: &'a dyn Fn() -> String,
}

const fn opt(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}

const ID: Pos = Pos {
    name: "id",
    nargs: Nargs::One,
    choices: &[],
    required: true,
};

const TOP_USAGE: &str = "usage: share_requests.py [-h] {list,done,fail} ...\n";
const TOP_HELP: &str = "usage: share_requests.py [-h] {list,done,fail} ...

Brief share queue

positional arguments:
  {list,done,fail}

options:
  -h, --help        show this help message and exit
";
const LIST_USAGE: &str = "usage: share_requests.py list [-h]\n";
const LIST_HELP: &str = "usage: share_requests.py list [-h]

options:
  -h, --help  show this help message and exit
";
const DONE_USAGE: &str = "usage: share_requests.py done [-h] --url URL --ext-id EXT_ID id\n";
const DONE_HELP: &str = "usage: share_requests.py done [-h] --url URL --ext-id EXT_ID id

positional arguments:
  id

options:
  -h, --help       show this help message and exit
  --url URL
  --ext-id EXT_ID
";
const FAIL_USAGE: &str = "usage: share_requests.py fail [-h] --error ERROR id\n";
const FAIL_HELP: &str = "usage: share_requests.py fail [-h] --error ERROR id

positional arguments:
  id

options:
  -h, --help     show this help message and exit
  --error ERROR
";

const SUBS: [Sub; 3] = [
    Sub {
        name: "list",
        opts: &[HELP],
        pos: &[],
        usage: LIST_USAGE,
        help: LIST_HELP,
    },
    Sub {
        name: "done",
        opts: &[HELP, opt("--url"), opt("--ext-id")],
        pos: &[ID],
        usage: DONE_USAGE,
        help: DONE_HELP,
    },
    Sub {
        name: "fail",
        opts: &[HELP, opt("--error")],
        pos: &[ID],
        usage: FAIL_USAGE,
        help: FAIL_HELP,
    },
];

const CLI: Cli = Cli {
    prog: "share_requests.py",
    usage: TOP_USAGE,
    help: TOP_HELP,
    top: &[HELP],
    dest: "cmd",
    names: &["list", "done", "fail"],
    required: true,
    subs: &SUBS,
};

/// Each command's `required=True` options, as indexes into its `opts`.
fn required(cmd: usize) -> &'static [usize] {
    match cmd {
        1 => &[1, 2],
        2 => &[1],
        _ => &[],
    }
}

fn value(a: &Args, i: usize) -> String {
    a.values.get(i).cloned().flatten().unwrap_or_default()
}

fn first_pos(a: &Args) -> String {
    a.pos
        .first()
        .cloned()
        .flatten()
        .and_then(|v| v.into_iter().next())
        .unwrap_or_default()
}

/// `r[key]` as `str()` prints it.
fn need(r: &crate::pyjson_load::PyValue, key: &str) -> Result<String, ShareError> {
    get(r, key).map(py_str).ok_or_else(|| ShareError::key(key))
}

/// The `list` lines, stopping at the first `KeyError` as the script does.
fn list(o: &Options, out: &mut String) -> Result<(), ShareError> {
    for r in queued(&o.inbox)? {
        let r = &r.0;
        let id = need(r, "id")?;
        let target = need(r, "target")?;
        let mb = match get(r, "mb_id") {
            None => return Err(ShareError::key("mb_id")),
            Some(v) if truthy(v) => py_str(v),
            Some(_) => "-".to_owned(),
        };
        let project = need(r, "project")?;
        let path = need(r, "path")?;
        let title = need(r, "title")?;
        out.push_str(&format!("{id} {target} {mb} {project}/{path} {title}\n"));
    }
    Ok(())
}

/// `share_requests.main(argv)`.
pub fn run(args: &[String], o: &Options) -> Outcome {
    let done_out = |stdout: String, stderr: String, code: i32| Outcome {
        stdout,
        stderr,
        code,
    };
    let (parsed, _) = argparse_sub::parse_top_required(&CLI, args, &|_, _, _| Ok(()), &required);
    let (cmd, a) = match parsed {
        Cmd::Run(i, a) => (i, a),
        Cmd::Help(text) => return done_out(text.into(), String::new(), 0),
        Cmd::Error(e) => return done_out(String::new(), e, 2),
        Cmd::None => return done_out(String::new(), String::new(), 0),
    };
    let mut stdout = String::new();
    // The closed request's `id` equals the `id` argument (the match is by string).
    let id = first_pos(&a);
    let result = match cmd {
        0 => list(o, &mut stdout),
        1 => {
            let url = value(&a, 1);
            done(&o.inbox, &id, &url, &value(&a, 2), &o.log, &(o.now)())
                .and_then(|r| need(&r.0, "target"))
                .map(|target| stdout.push_str(&format!("{id} done {target} {url}\n")))
        }
        _ => fail(&o.inbox, &id, &value(&a, 1), &(o.now)())
            .map(|_| stdout.push_str(&format!("{id} failed\n"))),
    };
    match result {
        Ok(()) => done_out(stdout, String::new(), 0),
        Err(e) => done_out(stdout, format!("share_requests: {e}\n"), 1),
    }
}
