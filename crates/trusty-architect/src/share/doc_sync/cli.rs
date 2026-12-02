//! `doc_sync.py`'s command line: `register | status | prepare-publish | record-publish | pull`.
//!
//! Why: the Architect runs the script by hand around each Drive publish and
//! pull; the port must take the same arguments and print the same JSON.
//! What: [`run`] parses argv as Python 3.14 argparse does (usage on stderr,
//! exit 2), calls the [`DocSync`] verb, and prints `json.dumps(res,
//! indent=2)`. A `sys.exit` refusal prints its text and exits 1.
//! `prepare-publish --run` creates `out/` and runs pandoc through `pandoc`;
//! a non-zero exit is the script's `CalledProcessError`.
//! Known gap: an uncaught exception prints `doc_sync: <Kind>: <text>` and
//! exits 1 where the script prints a traceback ending in that class.
//! Test: `share_doc_sync_matches_python_goldens`.

use super::{DocSync, DocSyncError, dirname, makedirs, os_error, raised};
use crate::argparse::{Args, HELP, Nargs, Opt, Pos};
use crate::argparse_sub::{self, Cli, Cmd, Sub};
use crate::pyjson_load::PyValue;
use crate::pystr::py_repr;
use crate::pyval::dumps;
use crate::share::ShareJson;
use crate::writers::{Outcome, outcome};

/// Runs a command (pandoc) with inherited stdio; its exit code.
pub type Runner<'a> = &'a dyn Fn(&[String]) -> std::io::Result<i32>;

const fn opt(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: true,
    }
}

const fn flag(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: false,
    }
}

const ID: Pos = Pos {
    name: "id",
    nargs: Nargs::One,
    choices: &[],
    required: true,
};

const TOP_USAGE: &str = "usage: doc_sync.py [-h]
                   {register,status,prepare-publish,record-publish,pull} ...
";
const TOP_HELP: &str = "usage: doc_sync.py [-h]
                   {register,status,prepare-publish,record-publish,pull} ...

doc_sync.py: publish markdown masters to Google Docs and capture Doc-side
edits back (Bob 2026-10-21 09:31Z).

positional arguments:
  {register,status,prepare-publish,record-publish,pull}

options:
  -h, --help            show this help message and exit
";
const REGISTER_USAGE: &str =
    "usage: doc_sync.py register [-h] --master MASTER --gdoc GDOC --account ACCOUNT
                            --title TITLE
                            id
";
const REGISTER_HELP: &str =
    "usage: doc_sync.py register [-h] --master MASTER --gdoc GDOC --account ACCOUNT
                            --title TITLE
                            id

positional arguments:
  id

options:
  -h, --help         show this help message and exit
  --master MASTER
  --gdoc GDOC
  --account ACCOUNT
  --title TITLE
";
const STATUS_USAGE: &str = "usage: doc_sync.py status [-h] [--export EXPORT] id\n";
const STATUS_HELP: &str = "usage: doc_sync.py status [-h] [--export EXPORT] id

positional arguments:
  id

options:
  -h, --help       show this help message and exit
  --export EXPORT
";
const PREPARE_USAGE: &str =
    "usage: doc_sync.py prepare-publish [-h] [--export EXPORT] [--force] [--run] id\n";
const PREPARE_HELP: &str =
    "usage: doc_sync.py prepare-publish [-h] [--export EXPORT] [--force] [--run] id

positional arguments:
  id

options:
  -h, --help       show this help message and exit
  --export EXPORT
  --force
  --run            run pandoc now
";
const RECORD_USAGE: &str = "usage: doc_sync.py record-publish [-h] --drive-version DRIVE_VERSION
                                  --export EXPORT [--at AT]
                                  id
";
const RECORD_HELP: &str = "usage: doc_sync.py record-publish [-h] --drive-version DRIVE_VERSION
                                  --export EXPORT [--at AT]
                                  id

positional arguments:
  id

options:
  -h, --help            show this help message and exit
  --drive-version DRIVE_VERSION
  --export EXPORT       post-publish Doc export (read-back)
  --at AT
";
const PULL_USAGE: &str =
    "usage: doc_sync.py pull [-h] --export EXPORT [--comments COMMENTS] [--apply]
                        id
";
const PULL_HELP: &str =
    "usage: doc_sync.py pull [-h] --export EXPORT [--comments COMMENTS] [--apply]
                        id

positional arguments:
  id

options:
  -h, --help           show this help message and exit
  --export EXPORT
  --comments COMMENTS
  --apply
";

const SUBS: [Sub; 5] = [
    Sub {
        name: "register",
        opts: &[
            HELP,
            opt("--master"),
            opt("--gdoc"),
            opt("--account"),
            opt("--title"),
        ],
        pos: &[ID],
        usage: REGISTER_USAGE,
        help: REGISTER_HELP,
    },
    Sub {
        name: "status",
        opts: &[HELP, opt("--export")],
        pos: &[ID],
        usage: STATUS_USAGE,
        help: STATUS_HELP,
    },
    Sub {
        name: "prepare-publish",
        opts: &[HELP, opt("--export"), flag("--force"), flag("--run")],
        pos: &[ID],
        usage: PREPARE_USAGE,
        help: PREPARE_HELP,
    },
    Sub {
        name: "record-publish",
        opts: &[HELP, opt("--drive-version"), opt("--export"), opt("--at")],
        pos: &[ID],
        usage: RECORD_USAGE,
        help: RECORD_HELP,
    },
    Sub {
        name: "pull",
        opts: &[HELP, opt("--export"), opt("--comments"), flag("--apply")],
        pos: &[ID],
        usage: PULL_USAGE,
        help: PULL_HELP,
    },
];

const CLI: Cli = Cli {
    prog: "doc_sync.py",
    usage: TOP_USAGE,
    help: TOP_HELP,
    top: &[HELP],
    dest: "cmd",
    names: &[
        "register",
        "status",
        "prepare-publish",
        "record-publish",
        "pull",
    ],
    required: true,
    subs: &SUBS,
};

/// Each command's `required=True` options, as indexes into its `opts`.
fn required(cmd: usize) -> &'static [usize] {
    match cmd {
        0 => &[1, 2, 3, 4],
        3 => &[1, 2],
        4 => &[1],
        _ => &[],
    }
}

fn value(a: &Args, i: usize) -> Option<String> {
    a.values.get(i).cloned().flatten()
}

fn flag_set(a: &Args, i: usize) -> bool {
    a.flags.get(i).copied().unwrap_or(false)
}

/// `subprocess.run(cmd, check=True)`.
fn run_checked(cmd: &[String], pandoc: Runner<'_>) -> Result<(), DocSyncError> {
    let code = pandoc(cmd).map_err(|e| os_error(&cmd[0], &e))?;
    if code == 0 {
        return Ok(());
    }
    let list: Vec<String> = cmd.iter().map(|c| py_repr(c)).collect();
    Err(raised(
        "CalledProcessError",
        format!(
            "Command '[{}]' returned non-zero exit status {code}.",
            list.join(", ")
        ),
    ))
}

fn verb(
    cmd: usize,
    a: &Args,
    ds: &DocSync<'_>,
    pandoc: Runner<'_>,
) -> Result<ShareJson, DocSyncError> {
    let id = a
        .pos
        .first()
        .cloned()
        .flatten()
        .and_then(|v| v.into_iter().next())
        .unwrap_or_default();
    let v = |i| value(a, i);
    match cmd {
        0 => ds.register(
            &id,
            &v(1).unwrap_or_default(),
            &v(2).unwrap_or_default(),
            &v(3).unwrap_or_default(),
            &v(4).unwrap_or_default(),
        ),
        1 => ds.status(&id, v(1).as_deref()),
        2 => {
            let res = ds.prepare_publish(&id, v(1).as_deref(), flag_set(a, 2))?;
            if flag_set(a, 3) {
                let items = match crate::pyval::get(&res.0, "pandoc") {
                    Some(PyValue::List(items)) => items.clone(),
                    _ => Vec::new(),
                };
                let cmd: Vec<String> = items.iter().map(crate::pyval::py_str).collect();
                let out = cmd.get(6).cloned().unwrap_or_default();
                makedirs(dirname(&out))?;
                run_checked(&cmd, pandoc)?;
            }
            Ok(res)
        }
        3 => ds.record_publish(
            &id,
            &v(1).unwrap_or_default(),
            &v(2).unwrap_or_default(),
            v(3).as_deref(),
        ),
        _ => ds.pull(
            &id,
            &v(1).unwrap_or_default(),
            v(2).as_deref(),
            flag_set(a, 3),
        ),
    }
}

/// `doc_sync.main(argv)`.
pub fn run(args: &[String], ds: &DocSync<'_>, pandoc: Runner<'_>) -> Outcome {
    let (parsed, _) = argparse_sub::parse_top_required(&CLI, args, &|_, _, _| Ok(()), &required);
    let (cmd, a) = match parsed {
        Cmd::Run(i, a) => (i, a),
        Cmd::Help(text) => return outcome(text.into(), String::new(), 0),
        Cmd::Error(e) => return outcome(String::new(), e, 2),
        Cmd::None => return outcome(String::new(), String::new(), 0),
    };
    match verb(cmd, &a, ds, pandoc) {
        Ok(res) => outcome(dumps(&res.0, Some(2), true) + "\n", String::new(), 0),
        Err(DocSyncError::Exit(msg)) => outcome(String::new(), msg + "\n", 1),
        Err(e) => outcome(String::new(), format!("doc_sync: {e}\n"), 1),
    }
}

/// The trial data dir of a checkout: `<checkout>/local/cache/shadow/doc-sync`.
pub fn shadow_dir(checkout: &std::path::Path) -> std::path::PathBuf {
    checkout.join("local/cache/shadow/doc-sync")
}

/// Why: until the flip the binary must not write the live registry,
/// snapshots, pull files or masters (#12296).
/// What: a [`DocSync`] over [`shadow_dir`] with `root` = the checkout and
/// the master sink `<shadow>/applied`. When the shadow has no
/// `registry.json`, the live one (`live_dir`: `DOC_SYNC_DIR`, else
/// `<checkout>/local/doc-sync`) is copied in first; live files are only read.
/// Test: `doc_sync_shadow_seeds_from_the_live_registry_and_writes_nothing_live`.
///
/// # Errors
/// The live registry cannot be read or the copy cannot be written.
pub fn shadow<'a>(
    checkout: &std::path::Path,
    live_dir: Option<&str>,
    now: &'a dyn Fn() -> String,
) -> Result<DocSync<'a>, DocSyncError> {
    let root = checkout.to_string_lossy().into_owned();
    let data_dir = shadow_dir(checkout).to_string_lossy().into_owned();
    let live = live_dir
        .filter(|d| !d.is_empty())
        .map_or_else(|| super::join(&root, "local/doc-sync"), str::to_owned);
    let seed = super::join(&data_dir, "registry.json");
    let from = super::join(&live, "registry.json");
    if !std::path::Path::new(&seed).exists() && std::path::Path::new(&from).exists() {
        let bytes = std::fs::read(&from).map_err(|e| os_error(&from, &e))?;
        makedirs(&data_dir)?;
        std::fs::write(&seed, bytes).map_err(|e| os_error(&seed, &e))?;
    }
    Ok(DocSync {
        master_sink: Some(super::join(&data_dir, "applied")),
        data_dir,
        root,
        now,
    })
}
