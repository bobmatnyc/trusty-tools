//! `architect-mcp.py`'s command line: `serve`, `reply`, `show`, `list`, `ack` (#12300 W4c),
//! and the port's own `owner`, `handoff`, `import`, `run-check`, `run-clear`,
//! `redirect` and `forward` (#14516).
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

use super::forward::forward_verb;
use super::missed::{check_run, clear_run};
use super::owners::{handoff_verb, import_verb, owner_verb};
use super::route::redirect_verb;
use super::rpc::serve;
use super::verbs::{ack, list, show};
use super::wake::{Options, reply_and_send};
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

const TOP_USAGE: &str = "usage: architect-mcp.py [-h]\n                        {serve,reply,show,list,ack,owner,handoff,import,run-check,run-clear,redirect,forward}\n                        ...\n";

const SUBS: [Sub; 12] = [
    Sub {
        name: "serve",
        opts: &[HELP],
        pos: &[],
        usage: "usage: architect-mcp.py serve [-h]\n",
        help: "usage: architect-mcp.py serve [-h]\n\noptions:\n  -h, --help  show this help message and exit\n",
    },
    Sub {
        name: "reply",
        // #14516: `--done`, `--task`, `--pointer` and `--send-held` are the port's own; the script has none.
        opts: &[
            HELP,
            flag("--force"),
            value("--done"),
            value("--task"),
            flag("--pointer"),
            flag("--send-held"),
        ],
        pos: &[one("id"), one("text")],
        usage: "usage: architect-mcp.py reply [-h] [--force] [--done DONE] [--task TASK]\n                              [--pointer] [--send-held]\n                              id text\n",
        help: "usage: architect-mcp.py reply [-h] [--force] [--done DONE] [--task TASK]\n                              [--pointer] [--send-held]\n                              id text\n\npositional arguments:\n  id\n  text\n\noptions:\n  -h, --help   show this help message and exit\n  --force      allow a short reply or a second reply to the same id\n  --done DONE  the completed task id (zz-T0x@0101 or T93), shown to the asking\n               Codex thread\n  --task TASK  the task id (zz-T0x@0101 or T93), shown to the asking Codex\n               thread\n  --pointer    send the asking Codex thread a pointer line, not the text\n  --send-held  send this reply although it was held before, if Codex now says\n               that the thread is pinned\n",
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
    Sub {
        name: "owner",
        opts: &[HELP],
        pos: &[one("task")],
        usage: "usage: architect-mcp.py owner [-h] task\n",
        help: "usage: architect-mcp.py owner [-h] task\n\npositional arguments:\n  task\n\noptions:\n  -h, --help  show this help message and exit\n",
    },
    Sub {
        name: "handoff",
        opts: &[HELP, value("--generation")],
        pos: &[one("task"), one("thread")],
        usage: "usage: architect-mcp.py handoff [-h] --generation GENERATION task thread\n",
        help: "usage: architect-mcp.py handoff [-h] --generation GENERATION task thread\n\npositional arguments:\n  task\n  thread                the Codex thread that gets the task\n\noptions:\n  -h, --help            show this help message and exit\n  --generation GENERATION\n                        the generation the task has now (see owner)\n",
    },
    Sub {
        name: "import",
        opts: &[HELP, value("--since")],
        pos: &[one("task"), one("thread")],
        usage: "usage: architect-mcp.py import [-h] --since SINCE task thread\n",
        help: "usage: architect-mcp.py import [-h] --since SINCE task thread\n\npositional arguments:\n  task\n  thread         the Codex thread that has the task\n\noptions:\n  -h, --help     show this help message and exit\n  --since SINCE  when it got the task (2026-01-01 or 2026-01-01T12:00:00Z)\n",
    },
    Sub {
        name: "run-check",
        opts: &[HELP, value("--thread"), value("--due")],
        pos: &[one("task")],
        usage: "usage: architect-mcp.py run-check [-h] --thread THREAD --due DUE task\n",
        help: "usage: architect-mcp.py run-check [-h] --thread THREAD --due DUE task\n\npositional arguments:\n  task\n\noptions:\n  -h, --help       show this help message and exit\n  --thread THREAD  the Codex thread the run works for\n  --due DUE        the planned time of the run (2026-01-01T12:00:00Z)\n",
    },
    Sub {
        name: "run-clear",
        opts: &[HELP],
        pos: &[one("id")],
        usage: "usage: architect-mcp.py run-clear [-h] id\n",
        help: "usage: architect-mcp.py run-clear [-h] id\n\npositional arguments:\n  id          the id of the missed run, as the hook shows it\n\noptions:\n  -h, --help  show this help message and exit\n",
    },
    Sub {
        name: "redirect",
        opts: &[HELP, value("--reference")],
        pos: &[one("id"), one("thread")],
        usage: "usage: architect-mcp.py redirect [-h] --reference REFERENCE id thread\n",
        help: "usage: architect-mcp.py redirect [-h] --reference REFERENCE id thread\n\npositional arguments:\n  id                    the message id\n  thread                the Codex thread that gets its replies from now on\n\noptions:\n  -h, --help            show this help message and exit\n  --reference REFERENCE\n                        where the owner's explicit redirect is on record\n",
    },
    // #14516: the second entry point over the one formatter; it replaces the Python forward helper.
    Sub {
        name: "forward",
        opts: &[HELP, value("--task")],
        pos: &[one("id"), one("message")],
        usage: "usage: architect-mcp.py forward [-h] --task TASK id message\n",
        help: "usage: architect-mcp.py forward [-h] --task TASK id message\n\npositional arguments:\n  id           the Codex message id\n  message      the id of the PM message whose text is the reply\n\noptions:\n  -h, --help   show this help message and exit\n  --task TASK  the task id (zz-T0x@0101 or T93) the text is a body of\n",
    },
];

const CLI: Cli = Cli {
    prog: "architect-mcp.py",
    usage: TOP_USAGE,
    help: "usage: architect-mcp.py [-h]
                        {serve,reply,show,list,ack,owner,handoff,import,run-check,run-clear,redirect,forward}
                        ...

architect-mcp.py: a local stdio MCP server so an outside agent can talk to the
Architect.

positional arguments:
  {serve,reply,show,list,ack,owner,handoff,import,run-check,run-clear,redirect,forward}
    serve               run the MCP server on stdio
    reply               Architect side: answer a message id
    show                Architect side: print the full body of a message id
    list                Architect side: list MCP messages (id ts sender kind
                        text80)
    ack                 Architect side: mark messages read with a note; sends
                        no reply
    owner               print which Codex thread owns a task
    handoff             Architect side: move a task to another Codex thread
    import              Architect side: record an owner kept by hand before
    run-check           a scheduled run: exit 1 and record a missed run unless
                        the thread owns the task
    run-clear           Architect side: a missed run is dealt with
    redirect            Architect side: the owner's explicit redirect of one
                        message's replies to another Codex thread
    forward             Architect side: send the text of a PM message as the
                        reply to a Codex message

options:
  -h, --help            show this help message and exit
",
    top: &[HELP],
    dest: "cmd",
    names: &[
        "serve",
        "reply",
        "show",
        "list",
        "ack",
        "owner",
        "handoff",
        "import",
        "run-check",
        "run-clear",
        "redirect",
        "forward",
    ],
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

/// The `required=True` options of `ack`, `handoff`, `import`, `run-check`, `redirect` and `forward`.
fn required(cmd: usize) -> &'static [usize] {
    match cmd {
        4 | 6 | 7 | 10 | 11 => &[1],
        8 => &[1, 2],
        _ => &[],
    }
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
    let given = |k: usize| a.values[k].as_deref().unwrap_or("");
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
        1 => {
            let opts = Options {
                force: a.flags[1],
                done: a.values[2].as_deref(),
                task: a.values[3].as_deref(),
                pointer: a.flags[4],
                send_held: a.flags[5],
            };
            reply_and_send(&first(0), &first(1), opts, d, &inbox)
        }
        2 => show(&first(0), &inbox),
        3 => {
            let older = a.values[3]
                .as_deref()
                .and_then(crate::poller::pyfmt::py_float);
            list(a.flags[1], a.values[2].as_deref(), older, d, &inbox)
        }
        4 => ack(&pos(0), given(1), d, &inbox),
        5 => owner_verb(&first(0), &inbox),
        6 => handoff_verb(&first(0), &first(1), given(1), d, &inbox),
        7 => import_verb(&first(0), &first(1), given(1), &inbox),
        8 => check_run(&first(0), given(1), given(2), d, &inbox),
        9 => clear_run(&first(0), d, &inbox),
        10 => redirect_verb(&first(0), &first(1), given(1), d, &inbox),
        _ => forward_verb(&first(0), &first(1), given(1), d, &inbox),
    };
    emit(&o, out, err)
}

/// Why: the shipped binary's whole process wiring, with the clock and the
/// nonce passed in, so a replay entry can fix both while the shipped binary
/// itself never reads a clock or nonce setting (#12028, D6a).
/// What: argv from the process; the checkout from `ARCHITECT_PROJECT_DIR`,
/// else the nearest `ARCHITECT.md` at or above the working directory; the
/// status commands from [`super::live_status`] beside the running binary;
/// the default verifier; then [`run`] on the process's own stdin, stdout and
/// stderr. A status variable that does not split prints its error and
/// returns 1.
/// Test: `architect_mcp_recordings_replay_clean_against_the_shipped_wiring`.
// #13503: moved out of `src/bin/trusty-architect-mcp.rs` so the replay entry
// shares it; the binary passes the system clock and `random_nonce`.
pub fn run_process(clock: &dyn crate::Clock, nonce: &dyn Fn() -> std::io::Result<String>) -> i32 {
    use std::path::{Path, PathBuf};
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let env = |k: &str| std::env::var(k).ok();
    // #12300: the stub passes the script's ROOT; a direct run looks above the cwd.
    let checkout = env("ARCHITECT_PROJECT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|d| crate::writers::find_checkout(&d))
        });
    let bin_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    let status = match super::live_status(&env, bin_dir.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            let _ = std::io::stderr().write_all(e.as_bytes());
            return 1;
        }
    };
    let deps = Deps {
        env: &env,
        checkout,
        status,
        clock,
        nonce,
        // #13006: `~/.cargo/bin/ta`, by absolute path.
        verifier: super::default_verifier(),
    };
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr();
    run(&args, &mut input, &mut out, &mut err, &deps)
}
