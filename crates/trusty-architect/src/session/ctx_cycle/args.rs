//! The `ctx-cycle.py` command line, as `argparse` reads it (#12289 W3a-3).
//!
//! Why: usage errors, `-h` and the `--live`/`--dry-run` group must print
//! argparse's text and exit 2, byte for byte.
//! What: [`parse`] returns the [`Args`] and whether `--resume-cost` was
//! given; [`USAGE`] and [`HELP_BODY`] are argparse's text for [`PROG`].
//! Test: `ctxcycle_cli_goldens_replay_against_the_port`.

use crate::argparse::{self, HELP, Nargs, Opt, Parsed, Pos};

/// The program name argparse prints (the port's, not `ctx-cycle.py`).
pub const PROG: &str = "trusty-architect-session ctx-cycle";

pub(crate) const USAGE: &str =
    "usage: trusty-architect-session ctx-cycle [-h] [--signal {S1,S2,S3,S4,S5}]
                                          [--live | --dry-run]
                                          [--project PROJECT] [--self]
                                          [--pilot]
                                          [--pause-snapshot PAUSE_SNAPSHOT]
                                          [--resume-cost]
                                          session
";

pub(crate) const HELP_BODY: &str = "
Gated /clear + IL resume for one session (dry run by default).

positional arguments:
  session

options:
  -h, --help            show this help message and exit
  --signal {S1,S2,S3,S4,S5}
  --live                send keys (default is a dry run)
  --dry-run             the default; accepted for clarity
  --project PROJECT     project dir (default: the schedule entry)
  --self                allow tm-architect
  --pilot               pilot cycle: needs --pause-snapshot
  --pause-snapshot PAUSE_SNAPSHOT
                        path of a fresh /tm-session-pause snapshot
  --resume-cost         print the first-turn usage and growth to first work of
                        SESSION's last live cycle
";

const SIGNALS: [&str; 5] = ["S1", "S2", "S3", "S4", "S5"];

const fn opt(long: &'static str, value: bool) -> Opt {
    Opt {
        long,
        short: None,
        value,
    }
}

const OPTS: [Opt; 9] = [
    HELP,
    opt("--signal", true),
    opt("--live", false),
    opt("--dry-run", false),
    opt("--project", true),
    opt("--self", false),
    opt("--pilot", false),
    opt("--pause-snapshot", true),
    opt("--resume-cost", false),
];

const SESSION: [Pos; 1] = [Pos {
    name: "session",
    nargs: Nargs::One,
    choices: &[],
    required: true,
}];

/// The parsed command line.
#[derive(Debug, Clone, Default)]
pub(crate) struct Args {
    pub(crate) session: String,
    pub(crate) signal: String,
    pub(crate) live: bool,
    pub(crate) project: Option<String>,
    pub(crate) self_clear: bool,
    pub(crate) pilot: bool,
    pub(crate) pause_snapshot: Option<String>,
}

/// The `--live` / `--dry-run` group's error, when both are given: argparse
/// names the later one first.
fn exclusive_clash(args: &[String]) -> Option<String> {
    let mut first: Option<&str> = None;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if a == "--" {
            break;
        }
        let name = a.split_once('=').map_or(a.as_str(), |(n, _)| n);
        if !name.starts_with("--") || name.len() < 3 {
            continue;
        }
        let hits: Vec<&Opt> = OPTS
            .iter()
            .filter(|o| o.long == name || o.long.starts_with(name))
            .collect();
        let Some(o) = hits
            .iter()
            .find(|o| o.long == name)
            .or(hits.first().filter(|_| hits.len() == 1))
        else {
            continue;
        };
        if o.value && !a.contains('=') {
            i += 1;
        }
        if matches!(o.long, "--live" | "--dry-run") {
            match first {
                Some(f) if f != o.long => {
                    return Some(format!(
                        "argument {}: not allowed with argument {f}",
                        o.long
                    ));
                }
                _ => first = Some(o.long),
            }
        }
    }
    None
}

/// `ap.parse_args(argv)`: `Ok(None)` for `-h`; `Err` is the error message.
pub(crate) fn parse(argv: &[String]) -> Result<Option<(Args, bool)>, String> {
    let check = |i: usize, v: &str| {
        if i == 1 && !SIGNALS.contains(&v) {
            return Err(argparse::invalid_choice("--signal", v, &SIGNALS));
        }
        Ok(())
    };
    let a = match argparse::parse_known(argv, &OPTS, &SESSION, &check) {
        Parsed::Help => return Ok(None),
        Parsed::Error(m) if m.starts_with("the following arguments are required") => {
            return Err(exclusive_clash(argv).unwrap_or(m));
        }
        Parsed::Error(m) => return Err(m),
        Parsed::Run(a) => a,
    };
    if let Some(m) = exclusive_clash(argv) {
        return Err(m);
    }
    if !a.extras.is_empty() {
        return Err(format!("unrecognized arguments: {}", a.extras.join(" ")));
    }
    let session = a
        .pos
        .first()
        .cloned()
        .flatten()
        .and_then(|v| v.into_iter().next())
        .unwrap_or_default();
    let args = Args {
        session,
        signal: a.values[1].clone().unwrap_or_default(),
        live: a.flags[2],
        project: a.values[4].clone().filter(|p| !p.is_empty()),
        self_clear: a.flags[5],
        pilot: a.flags[6],
        pause_snapshot: a.values[7].clone().filter(|p| !p.is_empty()),
    };
    Ok(Some((args, a.flags[8])))
}
