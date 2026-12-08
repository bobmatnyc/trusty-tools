//! `il-archive.py [--root R] [--projects-dir D] {dashboard,pm-ledger} ...` (#12294 W3e-2).
//!
//! Why: the drop-in for the script's command line, stdout, stderr and exit codes.
//! What: [`run`] parses the two subparser levels as `argparse` does (usage
//! errors exit 2), resolves the defaults, and runs the verb: `dashboard`
//! loads the Architect config first (an unusable one exits 2 before any
//! write), `pm-ledger` exits 2 for a ledger error, 1 for a failed memory
//! write or file write.
//! Test: `ilarchive_cli_goldens_replay_against_the_port`,
//! `ilarchive_goldens_replay_against_the_port`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::dashboard::{
    Run, Streams, archive_and_delete, prune_entries, retire_entries, store_error,
};
use super::ledger::{Ledger, prune};
use super::{ArchiveError, DEFAULT_PALACE, Memory, Palaces};
use crate::Clock;
use crate::argparse::{self, Args, HELP, Nargs, Opt, Parsed, Pos};
use crate::argparse_sub::{Cli, Cmd, Sub, parse_top};
use crate::dashboard::store::py::{Options, PyStore, abspath};
use crate::poller::pyfmt::py_int_text;
use crate::pystr::py_repr;
use crate::spec_drift::Outcome;
use crate::writers::no_checkout;

const PROG: &str = "il-archive.py";
const USAGE: &str = "usage: il-archive.py [-h] [--root ROOT] [--projects-dir PROJECTS_DIR]\n                     {dashboard,pm-ledger} ...\n";
const HELP_TEXT: &str = "usage: il-archive.py [-h] [--root ROOT] [--projects-dir PROJECTS_DIR]\n                     {dashboard,pm-ledger} ...\n\nArchive Intent Ledger items to memory, then remove them.\n\npositional arguments:\n  {dashboard,pm-ledger}\n\noptions:\n  -h, --help            show this help message and exit\n  --root ROOT\n  --projects-dir PROJECTS_DIR\n                        where local/projects/<name>.md palace lines live\n";
const DASH_USAGE: &str = "usage: il-archive.py dashboard [-h] {retire,prune} ...\n";
const DASH_HELP: &str = "usage: il-archive.py dashboard [-h] {retire,prune} ...\n\npositional arguments:\n  {retire,prune}\n\noptions:\n  -h, --help      show this help message and exit\n";
const LEDGER_USAGE: &str = "usage: il-archive.py pm-ledger [-h] {prune} ...\n";
const LEDGER_HELP: &str = "usage: il-archive.py pm-ledger [-h] {prune} ...\n\npositional arguments:\n  {prune}\n\noptions:\n  -h, --help  show this help message and exit\n";
const RETIRE_USAGE: &str = "usage: il-archive.py dashboard retire [-h] --prefix PREFIX\n                                      [--keep-free KEEP_FREE] [--dry-run]\n";
const RETIRE_HELP: &str = "usage: il-archive.py dashboard retire [-h] --prefix PREFIX\n                                      [--keep-free KEEP_FREE] [--dry-run]\n\noptions:\n  -h, --help            show this help message and exit\n  --prefix PREFIX\n  --keep-free KEEP_FREE\n  --dry-run\n";
const PRUNE_USAGE: &str = "usage: il-archive.py dashboard prune [-h] [--days DAYS] [--dry-run]\n";
const PRUNE_HELP: &str = "usage: il-archive.py dashboard prune [-h] [--days DAYS] [--dry-run]\n\noptions:\n  -h, --help   show this help message and exit\n  --days DAYS\n  --dry-run\n";
const LPRUNE_USAGE: &str = "usage: il-archive.py pm-ledger prune [-h] --project PROJECT [--days DAYS]\n                                     [--dry-run]\n";
const LPRUNE_HELP: &str = "usage: il-archive.py pm-ledger prune [-h] --project PROJECT [--days DAYS]\n                                     [--dry-run]\n\noptions:\n  -h, --help         show this help message and exit\n  --project PROJECT\n  --days DAYS\n  --dry-run\n";

const fn opt(long: &'static str, value: bool) -> Opt {
    Opt {
        long,
        short: None,
        value,
    }
}

const ACTION_DASH: [Pos; 1] = [Pos {
    name: "action",
    nargs: Nargs::Parser,
    choices: &["retire", "prune"],
    required: true,
}];
const ACTION_LEDGER: [Pos; 1] = [Pos {
    name: "action",
    nargs: Nargs::Parser,
    choices: &["prune"],
    required: true,
}];
const TOP: [Opt; 3] = [HELP, opt("--root", true), opt("--projects-dir", true)];
const RETIRE: [Opt; 4] = [
    HELP,
    opt("--prefix", true),
    opt("--keep-free", true),
    opt("--dry-run", false),
];
const PRUNE: [Opt; 3] = [HELP, opt("--days", true), opt("--dry-run", false)];
const LPRUNE: [Opt; 4] = [
    HELP,
    opt("--project", true),
    opt("--days", true),
    opt("--dry-run", false),
];

const CLI: Cli = Cli {
    prog: PROG,
    usage: USAGE,
    help: HELP_TEXT,
    top: &TOP,
    dest: "target",
    names: &["dashboard", "pm-ledger"],
    required: true,
    subs: &[
        Sub {
            name: "dashboard",
            opts: &[HELP],
            pos: &ACTION_DASH,
            usage: DASH_USAGE,
            help: DASH_HELP,
        },
        Sub {
            name: "pm-ledger",
            opts: &[HELP],
            pos: &ACTION_LEDGER,
            usage: LEDGER_USAGE,
            help: LEDGER_HELP,
        },
    ],
};

/// What one run reads.
pub struct Deps<'a> {
    /// `datetime.now(timezone.utc)`; the dashboard store stamps with it too.
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// The environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The whole environment, for the memory command.
    pub environ: &'a [(String, String)],
    /// The Architect checkout (the script's `REPO`), for the default paths.
    pub checkout: Option<&'a Path>,
    /// The working directory (`os.path.abspath`).
    pub cwd: &'a Path,
}

fn done(stdout: String, stderr: String, code: i32) -> Outcome {
    Outcome {
        stdout,
        stderr,
        code,
    }
}

fn int_check(name: &str, v: &str) -> Result<(), String> {
    py_int_text(v)
        .map(|_| ())
        .ok_or_else(|| format!("argument {name}: invalid int value: {}", py_repr(v)))
}

fn int_of(v: Option<&str>, default: i64) -> i64 {
    v.and_then(py_int_text)
        .map(|t| {
            t.parse().unwrap_or(if t.starts_with('-') {
                i64::MIN
            } else {
                i64::MAX
            })
        })
        .unwrap_or(default)
}

/// The action parser: `(name, opts, required, usage, help)`.
fn action(
    target: usize,
    word: &str,
) -> (&'static [Opt], &'static [usize], &'static str, &'static str) {
    match (target, word) {
        (0, "retire") => (&RETIRE, &[1], RETIRE_USAGE, RETIRE_HELP),
        (0, _) => (&PRUNE, &[], PRUNE_USAGE, PRUNE_HELP),
        _ => (&LPRUNE, &[1], LPRUNE_USAGE, LPRUNE_HELP),
    }
}

/// A parsed command line: `(target, action, top args, action args)`.
type Go = (usize, String, Args, Args);

fn parse(args: &[String]) -> Result<Go, Outcome> {
    let (cmd, top) = parse_top(&CLI, args, &|_, _, _| Ok(()));
    let (target, sub) = match cmd {
        Cmd::Run(i, a) => (i, a),
        Cmd::Help(h) => return Err(done(h.into(), String::new(), 0)),
        Cmd::Error(e) => return Err(done(String::new(), e, 2)),
        Cmd::None => {
            let e = argparse::error(USAGE, PROG, "the following arguments are required: target");
            return Err(done(String::new(), e, 2));
        }
    };
    let words = sub.pos.first().cloned().flatten().unwrap_or_default();
    let Some(word) = words.first().cloned() else {
        return Err(done(String::new(), String::new(), 2));
    };
    let (opts, need, usage, help) = action(target, &word);
    let check = |i: usize, v: &str| match opts[i].long {
        "--keep-free" | "--days" => int_check(opts[i].long, v),
        _ => Ok(()),
    };
    let a = match argparse::parse_known_required(&words[1..], opts, &[], need, &check) {
        Parsed::Run(a) => a,
        Parsed::Help => return Err(done(help.into(), String::new(), 0)),
        Parsed::Error(m) => {
            let prog = format!("{PROG} {} {word}", CLI.names[target]);
            return Err(done(String::new(), argparse::error(usage, &prog, &m), 2));
        }
    };
    let mut extras = top.extras.clone();
    extras.extend(a.extras.iter().cloned());
    if !extras.is_empty() {
        let msg = format!("unrecognized arguments: {}", extras.join(" "));
        return Err(done(String::new(), argparse::error(USAGE, PROG, &msg), 2));
    }
    Ok((target, word, top, a))
}

/// `main(argv)`: see the module doc.
pub fn run(args: &[String], d: &Deps<'_>) -> Outcome {
    let (target, word, top, a) = match parse(args) {
        Ok(go) => go,
        Err(o) => return o,
    };
    let mut s = Streams::default();
    let code = match go(target, &word, &top, &a, d, &mut s) {
        Ok(c) => c,
        Err(o) => return o,
    };
    done(s.out, s.err, code)
}

/// A default path under the checkout; #12294: none and no override refuses.
fn rooted(d: &Deps<'_>, rel: &str, hint: &str) -> Result<PathBuf, Outcome> {
    d.checkout
        .map(|c| c.join(rel))
        // #12294: departure: no checkout and no override refuses (exit 1).
        .ok_or_else(|| no_checkout("il-archive", hint))
}

fn go(
    target: usize,
    word: &str,
    top: &Args,
    a: &Args,
    d: &Deps<'_>,
    s: &mut Streams,
) -> Result<i32, Outcome> {
    let shown = match top.values[2].clone() {
        Some(p) => p,
        None => rooted(d, "local/projects", " (or pass --projects-dir)")?
            .to_string_lossy()
            .into_owned(),
    };
    let projects_dir = PathBuf::from(abspath(&shown, d.cwd));
    let memory = Memory {
        cmd: (d.env)("IL_ARCHIVE_MEMORY_CMD"),
        environ: d.environ,
    };
    let now = d.clock.now_unix();
    let now_us = (now * 1e6).round() as i64;
    let flag = |i: usize| a.flags.get(i).copied().unwrap_or(false);
    if target == 1 {
        let days = int_of(a.values[2].as_deref(), 7);
        let l = Ledger {
            project: abspath(a.values[1].as_deref().unwrap_or_default(), d.cwd),
            projects_shown: shown,
            projects_dir: &projects_dir,
            env: d.env,
            memory: &memory,
            dry_run: flag(3),
            now: now.floor() as i64,
            cutoff: now - days as f64 * 86_400.0,
        };
        return Ok(prune(&l, s));
    }
    let fail = |e: ArchiveError, s: &mut Streams| {
        s.err.push_str(&format!("error: {e}\n"));
        1
    };
    let config_root = match (d.env)("ARCHITECT_CONFIG").filter(|v| !v.is_empty()) {
        Some(_) => PathBuf::new(),
        None => rooted(d, "", " (or set ARCHITECT_CONFIG)")?,
    };
    let home = match crate::architect_config::load(&config_root, d.env) {
        Ok(c) if !c.memory_palace.is_empty() => c.memory_palace,
        Ok(_) => DEFAULT_PALACE.to_owned(),
        Err(e) => {
            s.err.push_str(&format!("error: {}\n", e.0));
            return Ok(2);
        }
    };
    let root = match top.values[1].clone().or_else(|| (d.env)("DASHBOARD_ROOT")) {
        Some(r) => r,
        None => rooted(d, "local/owner-queue", " (or set DASHBOARD_ROOT)")?
            .to_string_lossy()
            .into_owned(),
    };
    let schema_dir = d
        .checkout
        .map(|c| c.join("schemas/dashboard"))
        .unwrap_or_default();
    let store = match PyStore::new(
        &root,
        Options::default(),
        d.env,
        d.cwd,
        schema_dir,
        d.clock.clone(),
    ) {
        Ok(st) => st,
        Err(e) => return Ok(fail(store_error(&e), s)),
    };
    let architect = (d.env)("ARCHITECT_SESSION")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "tm-architect".into());
    let palaces = Palaces {
        projects_dir,
        architect: &architect,
    };
    let date = crate::il::time::fmt_min(now.floor() as i64)[..10].to_owned();
    let r = Run {
        store: &store,
        palaces: &palaces,
        memory: &memory,
        home: &home,
        dry_run: false,
        date,
    };
    let result = if word == "retire" {
        let prefix = a.values[1].clone().unwrap_or_default();
        let keep = int_of(
            a.values[2].as_deref(),
            crate::dashboard::pyderive::ids::KEEP_FREE,
        );
        let run = Run {
            dry_run: flag(3),
            ..r
        };
        retire_entries(&store, &prefix, keep, now, d.clock.as_ref()).and_then(|e| {
            archive_and_delete(&run, &e, "retired-ids", &format!("retire {prefix}"), s)
        })
    } else {
        let days = int_of(a.values[1].as_deref(), 7);
        let run = Run {
            dry_run: flag(2),
            ..r
        };
        let cutoff = now_us.saturating_sub(days.saturating_mul(86_400_000_000));
        prune_entries(&store, cutoff)
            .and_then(|e| archive_and_delete(&run, &e, "pruned", &format!("prune >={days}d"), s))
    };
    s.err.push_str(&store.take_stderr());
    Ok(match result {
        Ok(c) => c,
        Err(e) => fail(e, s),
    })
}
