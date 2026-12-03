//! `architect-mcp.py`'s command line: `serve`, `reply`, `show`, `list`, `ack` (#12300 W4c).
//!
//! Why: the stub execs this entry with the script's argv, so a bad command
//! line must fail with argparse's text and exit 2, and each verb must exit
//! the way the script does.
//! What: [`run`] parses with the shared subparser port (`ack`'s `ids` is
//! `nargs="+"`, its `--note` required; `list --older-than` is `type=float`),
//! finds the inbox (`ARCHITECT_INBOX_DIR`, else `SUPERVISOR_INBOX_DIR`, else
//! `<checkout>/inbox`), then runs the verb. `serve` streams to `out`; a crash
//! prints the traceback's last line on `err` and exits 1.
//! Test: the `bad-arg-*` and `help-*` recordings, `run_without_an_inbox_refuses`.

use std::io::{BufRead, Write};

use super::rpc::serve;
use super::verbs::{ack, list, reply, show};
use super::{Deps, Fault};
use crate::argparse::{HELP, Nargs, Opt, Pos};
use crate::argparse_sub::{self, Cli, Cmd, Sub};
use crate::writers::{Outcome, outcome};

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

const fn one(name: &'static str) -> Pos {
    Pos {
        name,
        nargs: Nargs::One,
        choices: &[],
        required: true,
    }
}

const TOP_USAGE: &str = "usage: architect-mcp.py [-h] {serve,reply,show,list,ack} ...\n";

const SUBS: [Sub; 5] = [
    Sub {
        name: "serve",
        opts: &[HELP],
        pos: &[],
        usage: "usage: architect-mcp.py serve [-h]\n",
        help: "usage: architect-mcp.py serve [-h]\n\noptions:\n  -h, --help  show this help message and exit\n",
    },
    Sub {
        name: "reply",
        opts: &[HELP, flag("--force")],
        pos: &[one("id"), one("text")],
        usage: "usage: architect-mcp.py reply [-h] [--force] id text\n",
        help: "usage: architect-mcp.py reply [-h] [--force] id text\n\npositional arguments:\n  id\n  text\n\noptions:\n  -h, --help  show this help message and exit\n  --force     allow a short reply or a second reply to the same id\n",
    },
    Sub {
        name: "show",
        opts: &[HELP],
        pos: &[one("id")],
        usage: "usage: architect-mcp.py show [-h] id\n",
        help: "usage: architect-mcp.py show [-h] id\n\npositional arguments:\n  id\n\noptions:\n  -h, --help  show this help message and exit\n",
    },
    Sub {
        name: "list",
        opts: &[
            HELP,
            flag("--unread"),
            value("--kind"),
            value("--older-than"),
        ],
        pos: &[],
        usage: "usage: architect-mcp.py list [-h] [--unread] [--kind KIND] [--older-than MIN]\n",
        help: "usage: architect-mcp.py list [-h] [--unread] [--kind KIND] [--older-than MIN]\n\noptions:\n  -h, --help        show this help message and exit\n  --unread\n  --kind KIND\n  --older-than MIN\n",
    },
    Sub {
        name: "ack",
        opts: &[HELP, value("--note")],
        pos: &[Pos {
            name: "ids",
            nargs: Nargs::Plus,
            choices: &[],
            required: true,
        }],
        usage: "usage: architect-mcp.py ack [-h] --note NOTE ids [ids ...]\n",
        help: "usage: architect-mcp.py ack [-h] --note NOTE ids [ids ...]\n\npositional arguments:\n  ids\n\noptions:\n  -h, --help   show this help message and exit\n  --note NOTE\n",
    },
];

const CLI: Cli = Cli {
    prog: "architect-mcp.py",
    usage: TOP_USAGE,
    help: "usage: architect-mcp.py [-h] {serve,reply,show,list,ack} ...

architect-mcp.py: a local stdio MCP server so an outside agent can talk to the
Architect.

positional arguments:
  {serve,reply,show,list,ack}
    serve               run the MCP server on stdio
    reply               Architect side: answer a message id
    show                Architect side: print the full body of a message id
    list                Architect side: list MCP messages (id ts sender kind
                        text80)
    ack                 Architect side: mark messages read with a note; sends
                        no reply

options:
  -h, --help            show this help message and exit
",
    top: &[HELP],
    dest: "cmd",
    names: &["serve", "reply", "show", "list", "ack"],
    required: true,
    subs: &SUBS,
};

/// `list --older-than`'s `type=float`.
fn check(cmd: usize, opt: usize, v: &str) -> Result<(), String> {
    if cmd == 3 && opt == 3 && crate::poller::pyfmt::py_float(v).is_none() {
        return Err(format!(
            "argument --older-than: invalid float value: {}",
            crate::pystr::py_repr(v)
        ));
    }
    Ok(())
}

/// `ack`'s `--note` is `required=True`.
fn required(cmd: usize) -> &'static [usize] {
    if cmd == 4 { &[1] } else { &[] }
}

/// Writes a finished verb's streams; returns its exit code.
fn emit(o: &Outcome, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let wrote = out
        .write_all(o.stdout.as_bytes())
        .and_then(|()| out.flush())
        .and_then(|()| err.write_all(o.stderr.as_bytes()));
    match wrote {
        Ok(()) => o.code,
        Err(e) => {
            let _ = writeln!(err, "{}", crate::inbox::receipt::py_os_error(&e, None));
            1
        }
    }
}

/// Why: `main(argv)`; one body for the shipped binary and the replay entry (D6a).
/// What: as the module doc says; returns the exit code.
/// Test: the `architect_mcp` recordings in `tests/replay_architect_mcp.rs`.
pub fn run(
    args: &[String],
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
    d: &Deps<'_>,
) -> i32 {
    let (index, a) = match argparse_sub::parse_top_required(&CLI, args, &check, &required).0 {
        Cmd::Run(i, a) => (i, a),
        Cmd::Help(text) => return emit(&outcome(text.into(), String::new(), 0), out, err),
        Cmd::Error(e) => return emit(&outcome(String::new(), e, 2), out, err),
        Cmd::None => {
            let e = crate::argparse::error(
                TOP_USAGE,
                "architect-mcp.py",
                "the following arguments are required: cmd",
            );
            return emit(&outcome(String::new(), e, 2), out, err);
        }
    };
    let Some(inbox) = d.inbox() else {
        let o = crate::writers::no_checkout("trusty-architect-mcp", " and no ARCHITECT_INBOX_DIR");
        return emit(&o, out, err);
    };
    let pos = |k: usize| a.pos.get(k).cloned().flatten().unwrap_or_default();
    let first = |k: usize| pos(k).into_iter().next().unwrap_or_default();
    let o = match index {
        0 => {
            return match serve(input, out, err, d, &inbox) {
                Ok(()) => 0,
                Err(Fault::Crash(line)) => {
                    let _ = writeln!(err, "{line}");
                    1
                }
                // `serve` answers a value fault itself; it never returns one.
                Err(Fault::Value) => 1,
            };
        }
        1 => reply(&first(0), &first(1), a.flags[1], d, &inbox),
        2 => show(&first(0), &inbox),
        3 => {
            let older = a.values[3]
                .as_deref()
                .and_then(crate::poller::pyfmt::py_float);
            list(a.flags[1], a.values[2].as_deref(), older, d, &inbox)
        }
        _ => ack(&pos(0), a.values[1].as_deref().unwrap_or(""), d, &inbox),
    };
    emit(&o, out, err)
}
