//! The inbox command line: `pm-notify.sh`, `pm_intake.py`'s cursor verbs, the hook installer and the injection block (#12288).
//!
//! Why: PMs queue messages with `pm-notify.sh`, the Architect lists and acks
//! them with `pm_intake.py unread|ack|ack-through|push-due`, and projects get
//! the push hook from `install-notify-hook.sh`; the port answers each the
//! same way on stdout and in its exit code.
//! What: [`run`] dispatches `pm-notify` (`pm_intake.notify`: one JSON line
//! appended with one `O_APPEND` write and read back, `queued-local <id>: …`;
//! a failed append exits 2, #12320), `receipt ID`, `unread [--wake-only]`,
//! `ack IDS --outcome T [--no-reply-needed]`, `ack-through ID --outcome T`,
//! `push-due [--mark]`, `inject` (the hook block), `record-wake RESULT` and
//! `install-hook DIR [--remove]`. The inbox is `ARCHITECT_INBOX_DIR`, else
//! `SUPERVISOR_INBOX_DIR`, else `<checkout>/inbox`.
//! Divergence: argparse error text for `pm-notify` covers the required,
//! missing-value, bad `--pr` and unrecognized cases only; `ack` with no ids
//! is reported the argparse way but by this module, not the shared parser.
//! Test: `inbox_cursor_matches_python_goldens` (tests/inbox_parity.rs).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::cursor::{Inbox, line};
use super::escalate::{SummarySync, inject_block};
use super::install::install_hook;
use super::receipt::{append_read_back, receipt};
use crate::argparse::{self, Args, HELP, Nargs, Opt, Parsed, Pos};
use crate::classify::alerts::iso;
use crate::clock::Clock;
use crate::profiles::odict::text;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::dumps;
use crate::writers::{Outcome, outcome};

/// What one run reads from its surroundings.
pub struct Options<'a> {
    /// The Architect checkout, when found.
    pub checkout: Option<PathBuf>,
    /// The process environment.
    pub environ: Vec<(String, String)>,
    /// Wall time.
    pub clock: Arc<dyn Clock + Send + Sync>,
    /// The hook command `install-hook` writes.
    pub hook_command: &'a dyn Fn(&Path) -> String,
    /// The dashboard side of `inject`'s escalation.
    pub sync: &'a dyn SummarySync,
}

const NOTIFY_USAGE: &str = "usage: pm-notify.sh [-h] --kind KIND --session SESSION [--pr PR] [--head HEAD]\n                    [--urgent [URGENT]]\n                    text [text ...]\n";
const NOTIFY_HELP: &str = concat!(
    "usage: pm-notify.sh [-h] --kind KIND --session SESSION [--pr PR] [--head HEAD]\n                    [--urgent [URGENT]]\n                    text [text ...]\n\n",
    "Queue a message for the Architect.\n\npositional arguments:\n  text\n\noptions:\n",
    "  -h, --help         show this help message and exit\n  --kind KIND        decision|blocker|head|done|ack|progress|fyi\n",
    "  --session SESSION  the sending PM's tmux session\n  --pr PR\n  --head HEAD        head SHA (7+ hex); required for kind head\n",
    "  --urgent [URGENT]  wake whatever the kind (e.g. --urgent prod)\n"
);
const NAMES: [&str; 6] = [
    "--help",
    "--kind",
    "--session",
    "--pr",
    "--head",
    "--urgent",
];

enum Notify {
    Run(Vec<Option<String>>, Vec<String>),
    Help,
    Error(String),
}

fn looks_option(a: &str) -> bool {
    a.starts_with('-') && a.len() > 1 && crate::poller::pyfmt::py_float(a).is_none()
}

/// `pm_intake.notify`'s argparse: `--kind`, `--session` (required), `--pr` (int), `--head`, `--urgent [V]`, `text...`.
fn parse_notify(args: &[String]) -> Notify {
    let mut vals: Vec<Option<String>> = vec![None; NAMES.len()];
    let (mut text_words, mut extras) = (Vec::new(), Vec::new());
    let (mut i, mut rest, mut text_closed) = (0, false, false);
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if !rest && a == "--" {
            rest = true;
            continue;
        }
        if rest || !looks_option(a) {
            if text_closed && !text_words.is_empty() {
                extras.push(a.clone());
            } else {
                text_words.push(a.clone());
            }
            continue;
        }
        if !text_words.is_empty() {
            text_closed = true;
        }
        if a == "-h" {
            return Notify::Help;
        }
        let (name, inline) = a
            .split_once('=')
            .map_or((a.as_str(), None), |(n, v)| (n, Some(v.to_owned())));
        let hits: Vec<usize> = (0..NAMES.len())
            .filter(|&k| NAMES[k] == name || (name.starts_with("--") && NAMES[k].starts_with(name)))
            .collect();
        let k = match hits.as_slice() {
            [k] => *k,
            [] => {
                extras.push(a.clone());
                continue;
            }
            many => {
                let all: Vec<&str> = many.iter().map(|k| NAMES[*k]).collect();
                return Notify::Error(format!(
                    "ambiguous option: {name} could match {}",
                    all.join(", ")
                ));
            }
        };
        let k = NAMES.iter().position(|n| *n == name).unwrap_or(k);
        let value = match (k, inline) {
            (0, _) => return Notify::Help,
            (_, Some(v)) => v,
            (5, None) => match args.get(i) {
                Some(v) if !looks_option(v) && v != "--" => {
                    i += 1;
                    v.clone()
                }
                _ => "yes".to_owned(),
            },
            (_, None) => match args.get(i) {
                Some(v) if !looks_option(v) => {
                    i += 1;
                    v.clone()
                }
                _ => {
                    return Notify::Error(format!(
                        "argument {}: expected one argument",
                        flag_name(k)
                    ));
                }
            },
        };
        if k == 3 && crate::poller::pyfmt::py_int(&value).is_none() {
            return Notify::Error(format!(
                "argument --pr: invalid int value: {}",
                crate::pystr::py_repr(&value)
            ));
        }
        vals[k] = Some(value);
    }
    let missing: Vec<&str> = [
        (vals[1].is_none(), "--kind"),
        (vals[2].is_none(), "--session"),
        (text_words.is_empty(), "text"),
    ]
    .iter()
    .filter(|(m, _)| *m)
    .map(|(_, n)| *n)
    .collect();
    if !missing.is_empty() {
        return Notify::Error(format!(
            "the following arguments are required: {}",
            missing.join(", ")
        ));
    }
    if !extras.is_empty() {
        return Notify::Error(format!("unrecognized arguments: {}", extras.join(" ")));
    }
    Notify::Run(vals, text_words)
}

fn flag_name(k: usize) -> &'static str {
    NAMES[k]
}

fn notify(args: &[String], inbox: &Inbox, now: f64) -> Outcome {
    let (vals, words) = match parse_notify(args) {
        Notify::Run(v, w) => (v, w),
        Notify::Help => return outcome(NOTIFY_HELP.to_owned(), String::new(), 0),
        Notify::Error(m) => {
            return outcome(
                String::new(),
                argparse::error(NOTIFY_USAGE, "pm-notify.sh", &m),
                2,
            );
        }
    };
    let mut msg = vec![("ts", text(&iso(now)))];
    msg.push(("session", text(vals[2].as_deref().unwrap_or(""))));
    msg.push(("kind", text(vals[1].as_deref().unwrap_or(""))));
    if let Some(pr) = vals[3].as_deref().and_then(crate::poller::pyfmt::py_int) {
        msg.push(("pr", PyValue::Int(PyInt::Small(pr))));
    }
    for (k, key) in [(4, "head"), (5, "urgent")] {
        if let Some(v) = &vals[k] {
            msg.push((key, text(v)));
        }
    }
    msg.push(("text", text(&words.join(" "))));
    let text = dumps(&crate::profiles::odict::dict(msg), None, false);
    let path = inbox.path("pm-messages.jsonl");
    // #12320 (bundled #10723): read back, never a bare `queued`; a failed append exits 2.
    if let Err(e) = append_read_back(&path, format!("{text}\n").as_bytes()) {
        return outcome(
            String::new(),
            format!("pm_intake: append failed {e}; not queued\n"),
            2,
        );
    }
    let mid: String = crate::sha1::sha1_hex(text.as_bytes())
        .chars()
        .take(12)
        .collect();
    // #13477: the receipt hint names the Rust verb.
    outcome(
        format!(
            "queued-local {mid}: appended to {}, delivery unconfirmed (not yet acked by the Architect; do not resend; check: trusty-architect-inbox receipt {mid})\n",
            path.display()
        ),
        String::new(),
        0,
    )
}

const fn flag(long: &'static str) -> Opt {
    Opt {
        long,
        short: None,
        value: false,
    }
}
const OUTCOME: Opt = Opt {
    long: "--outcome",
    short: None,
    value: true,
};
const ACK_OPTS: [Opt; 3] = [HELP, OUTCOME, flag("--no-reply-needed")];
const ACK_USAGE: &str = "usage: pm_intake.py ack [-h] --outcome OUTCOME [--no-reply-needed]\n                        ids [ids ...]\n";
const THROUGH_USAGE: &str =
    "usage: pm_intake.py ack-through [-h] --outcome OUTCOME [--no-reply-needed] ids\n";
const REPLY_HELP: &str = "  -h, --help         show this help message and exit\n  --outcome OUTCOME\n  --no-reply-needed\n";

/// One cursor verb's parse: its settings, or the help / error outcome.
fn parse_verb(cmd: &str, args: &[String]) -> Result<Args, Outcome> {
    let (opts, pos, usage, help): (&[Opt], &[Pos], String, String) = match cmd {
        "unread" => (
            &[HELP, flag("--wake-only")],
            &[],
            "usage: pm_intake.py unread [-h] [--wake-only]\n".into(),
            "\noptions:\n  -h, --help   show this help message and exit\n  --wake-only\n".into(),
        ),
        "push-due" => (
            &[HELP, flag("--mark")],
            &[],
            "usage: pm_intake.py push-due [-h] [--mark]\n".into(),
            "\noptions:\n  -h, --help  show this help message and exit\n  --mark\n".into(),
        ),
        "ack" => (
            &ACK_OPTS,
            &[Pos {
                name: "ids",
                nargs: Nargs::Star,
                choices: &[],
                required: false,
            }],
            ACK_USAGE.into(),
            format!("\npositional arguments:\n  ids\n\noptions:\n{REPLY_HELP}"),
        ),
        _ => (
            &ACK_OPTS,
            &[Pos {
                name: "ids",
                nargs: Nargs::One,
                choices: &[],
                required: true,
            }],
            THROUGH_USAGE.into(),
            format!("\npositional arguments:\n  ids\n\noptions:\n{REPLY_HELP}"),
        ),
    };
    let prog = format!("pm_intake.py {cmd}");
    let err = |m: &str| outcome(String::new(), argparse::error(&usage, &prog, m), 2);
    match argparse::parse_known(args, opts, pos, &|_, _| Ok(())) {
        Parsed::Help => Err(outcome(format!("{usage}{help}"), String::new(), 0)),
        Parsed::Error(m) => Err(err(&m)),
        Parsed::Run(a) => {
            let ids_missing = cmd == "ack"
                && a.pos
                    .first()
                    .cloned()
                    .flatten()
                    .unwrap_or_default()
                    .is_empty();
            let outcome_missing =
                cmd.starts_with("ack") && a.values.get(1).cloned().flatten().is_none();
            let missing: Vec<&str> = [(ids_missing, "ids"), (outcome_missing, "--outcome")]
                .iter()
                .filter(|(m, _)| *m)
                .map(|(_, n)| *n)
                .collect();
            if !missing.is_empty() {
                return Err(err(&format!(
                    "the following arguments are required: {}",
                    missing.join(", ")
                )));
            }
            if !a.extras.is_empty() {
                return Err(err(&format!(
                    "unrecognized arguments: {}",
                    a.extras.join(" ")
                )));
            }
            Ok(a)
        }
    }
}

fn summary(ids: &[String]) -> String {
    match (ids.first(), ids.last()) {
        (Some(f), Some(l)) => format!("acked {} first={f} last={l}\n", ids.len()),
        _ => format!("acked {}\n", ids.len()),
    }
}

fn cursor(cmd: &str, args: &[String], inbox: &Inbox, now: f64) -> Outcome {
    let a = match parse_verb(cmd, args) {
        Ok(a) => a,
        Err(o) => return o,
    };
    let io_fail = |e: std::io::Error| outcome(String::new(), format!("{e}\n"), 1);
    let ids: Vec<String> = a.pos.first().cloned().flatten().unwrap_or_default();
    let outcome_text = a.values.get(1).cloned().flatten().unwrap_or_default();
    let no_reply = a.flags.get(2).copied().unwrap_or(false);
    let result = match cmd {
        "unread" => {
            let out: String = inbox
                .unread(a.flags[1])
                .iter()
                .map(|m| format!("{} [{}]\n", line(m), m.cls()))
                .collect();
            return outcome(out, String::new(), 0);
        }
        "push-due" => {
            return match inbox.push_due(a.flags[1], now) {
                Ok(ids) => outcome(format!("{}\n", ids.join("\n")), String::new(), 0),
                Err(e) => io_fail(e),
            };
        }
        "ack" => inbox
            .ack(&ids, &outcome_text, now, no_reply)
            .map(|r| r.map(|done| (done, Vec::new()))),
        _ => {
            let mut skipped = Vec::new();
            let first = ids.first().cloned().unwrap_or_default();
            inbox
                .ack_through(&first, &outcome_text, now, no_reply, &mut skipped)
                .map(|r| r.map(|done| (done, skipped)))
        }
    };
    match result {
        Err(e) => io_fail(e),
        Ok(Err(e)) => outcome(String::new(), format!("pm_intake: {e}\n"), 1),
        // #12320: the bundled `ack-through` prints no note for a skipped MCP message.
        Ok(Ok((done, _skipped))) => outcome(summary(&done), String::new(), 0),
    }
}

/// `pm_intake.py`'s own usage line (`sys.exit(str)`); #13477: the exec shim passes argv through, so the binary prints it.
const PY_USAGE: &str = "usage: pm_intake.py notify --kind K --session S [--pr N --head SHA --urgent] text | receipt <id> | unread [--wake-only] | ack <id>... --outcome T [--no-reply-needed] | ack-through <id> --outcome T [--no-reply-needed] | push-due [--mark]\n";

/// `pm_intake.py`'s top-level usage error: [`PY_USAGE`] on stderr, exit 1 (#13477).
fn py_usage() -> Outcome {
    outcome(String::new(), PY_USAGE.to_owned(), 1)
}

/// Why: one entry for the inbox verbs, shared by the binary and the parity tests.
/// What: as the module doc says; `notify` is `pm-notify` (`pm_intake.py`'s
/// verb, #13477). No command, an unknown one or a `receipt` of the wrong
/// arity prints `pm_intake.py`'s usage line and exits 1, as the script does.
/// Test: `inbox_cursor_matches_python_goldens`,
/// `pm_intake_top_level_usage_exits_1_like_python`.
pub fn run(args: &[String], opts: &Options<'_>) -> Outcome {
    let env = |k: &str| {
        opts.environ
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    let now = opts.clock.now_unix();
    // #13477: `pm_intake.py`'s top-level usage error exits 1, not 2.
    let Some((cmd, rest)) = args.split_first() else {
        return py_usage();
    };
    // The usage error needs no inbox, as in the script.
    let known = [
        "pm-notify",
        "notify",
        "unread",
        "ack",
        "ack-through",
        "push-due",
        "inject",
        "record-wake",
        "install-hook",
    ];
    if !(known.contains(&cmd.as_str()) || (cmd == "receipt" && rest.len() == 1)) {
        return py_usage();
    }
    if cmd == "install-hook" {
        let Some(inbox) = Inbox::locate(&env, opts.checkout.as_deref()) else {
            return crate::writers::no_checkout("install-hook", "");
        };
        return install_hook(rest, &(opts.hook_command)(&inbox.dir), "install-hook");
    }
    let Some(inbox) = Inbox::locate(&env, opts.checkout.as_deref()) else {
        return crate::writers::no_checkout(cmd, "");
    };
    match cmd.as_str() {
        // #13477: `notify` is `pm_intake.py`'s name for the verb.
        "pm-notify" | "notify" => notify(rest, &inbox, now),
        // #12320: `pm_intake.py receipt <id>`; any other arity is a usage error.
        "receipt" => match rest {
            [mid] => match receipt(&inbox, mid) {
                (2, line) => outcome(String::new(), format!("{line}\n"), 2),
                (code, line) => outcome(format!("{line}\n"), String::new(), code),
            },
            _ => py_usage(),
        },
        "unread" | "ack" | "ack-through" | "push-due" => cursor(cmd, rest, &inbox, now),
        "inject" => match inject_block(&inbox, now, opts.sync) {
            Ok(Some(block)) => outcome(format!("{block}\n"), String::new(), 0),
            Ok(None) => outcome(String::new(), String::new(), 0),
            Err(e) => outcome(String::new(), format!("{e}\n"), 1),
        },
        "record-wake" => {
            match inbox.record_wake_result(rest.first().map_or("", String::as_str), now) {
                Ok(()) => outcome(String::new(), String::new(), 0),
                Err(e) => outcome(String::new(), format!("{e}\n"), 1),
            }
        }
        _ => py_usage(),
    }
}
