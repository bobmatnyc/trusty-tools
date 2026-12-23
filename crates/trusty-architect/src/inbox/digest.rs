//! `pm-digest.py`: what the PMs sent since the last wake, in at most 20
//! lines (D10), ported for #12301 wire-2.
//!
//! Why: held messages (ack, progress, fyi) never wake the Architect; it reads
//! them in this digest. The script loads `pm_intake.py` for `classify`, so
//! `pm_intake.py` cannot become an exec shim (#13477 C3) while the digest is
//! Python.
//! What: [`run`] is the command line (`--since last|ISO`, `--no-advance`,
//! `--all`, argparse's errors and help). It reads `pm-messages.jsonl` lines
//! with a `ts` after the cutoff (`digest-state.json`'s `last_wake`, or
//! `--since`), prints [`build`]'s lines, and unless `--no-advance` writes
//! `{"last_wake": <now>}`. [`build`] lists the wakes first, then one line per
//! (session, kind) of held messages with a count; lines are cut to 110
//! characters, and past 19 body lines the rest collapse to
//! `+N more, run with --all`. The poller's one-line wake digest is
//! `poller::digest`, not this.
//! Timestamps parse as `strptime(ts, "%Y-%m-%dT%H:%M:%SZ")`. Known gaps: a
//! `last_wake` that is not a string reads as none (the script raises), and a
//! second of 60 or 61 is refused (`time.strptime` takes it).
//! Test: `digest_matches_python_goldens` (tests/pm_intake_wire2.rs).

use std::fs;
use std::path::Path;

use serde_json::{Map, Value};

use super::cursor::Inbox;
use crate::argparse::{self, HELP, Opt, Parsed};
use crate::classify::alerts::iso;
use crate::poller::digest::pm_message_wakes;
use crate::poller::pm_intake::field;
use crate::poller::row_text::{line_text, render_kind, row_text};
use crate::writers::{Outcome, outcome};

/// The script's name in its usage and error lines.
const PROG: &str = "pm-digest.py";
/// At most this many lines, the head included, without `--all`.
const MAX_LINES: usize = 20;
/// A body line is cut to this many characters.
const MAX_WIDTH: usize = 110;

const OPTS: [Opt; 4] = [
    HELP,
    Opt {
        long: "--since",
        short: None,
        value: true,
    },
    Opt {
        long: "--no-advance",
        short: None,
        value: false,
    },
    Opt {
        long: "--all",
        short: None,
        value: false,
    },
];

fn usage() -> String {
    argparse::usage(PROG, "[-h] [--since SINCE] [--no-advance] [--all]")
}

fn help() -> String {
    format!(
        "{}\nDigest of PM messages since the last wake.\n\noptions:\n  \
         -h, --help     show this help message and exit\n  \
         --since SINCE  last (default) or an ISO UTC time\n  \
         --no-advance   read only; keep last_wake\n  \
         --all          no 20-line cap\n",
        usage()
    )
}

/// `pm-digest.py main(argv)`.
///
/// Why: the C3 shim for `pm-digest.py` execs this (#13477), so it answers
/// the script's command line byte for byte.
/// What: parses `args` (argv after the program name); `-h` prints the help,
/// a bad argument is argparse's error (exit 2). The inbox is
/// `ARCHITECT_INBOX_DIR`, else `SUPERVISOR_INBOX_DIR`, else
/// `<checkout>/inbox`; with none, exit 1. `--since last` (the default) reads
/// `digest-state.json` (a missing or bad file is no cutoff); a `--since`
/// that is not `YYYY-MM-DDTHH:MM:SSZ` is exit 1, as the script's
/// `ValueError`. Without `--no-advance` the state file gets `iso(now)`; a
/// failed write is exit 1 after the digest is printed.
/// Test: `digest_matches_python_goldens`.
pub fn run(
    args: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    checkout: Option<&Path>,
    now: f64,
) -> Outcome {
    let a = match argparse::parse(args, &OPTS, false) {
        Parsed::Run(a) => a,
        Parsed::Help => return outcome(help(), String::new(), 0),
        Parsed::Error(msg) => {
            return outcome(String::new(), argparse::error(&usage(), PROG, &msg), 2);
        }
    };
    let Some(inbox) = Inbox::locate(env, checkout) else {
        return crate::writers::no_checkout(PROG, "");
    };
    let state_path = inbox.path("digest-state.json");
    let since = match a.values[1].as_deref() {
        None | Some("last") => last_wake(&state_path),
        Some(s) => Some(s.to_owned()),
    }
    .filter(|s| !s.is_empty());
    let cutoff = match since.as_deref().map(|s| (s, parse_ts(s))) {
        None => 0.0,
        Some((_, Some(t))) => t,
        Some((s, None)) => {
            let err = format!(
                "ValueError: time data {} does not match format '%Y-%m-%dT%H:%M:%SZ'\n",
                crate::pystr::py_repr(s)
            );
            return outcome(String::new(), err, 1);
        }
    };
    let label = since.map_or_else(
        || "start".to_owned(),
        |s| s.chars().skip(11).take(5).collect::<String>() + "Z",
    );
    let msgs = since_cutoff(&inbox.path("pm-messages.jsonl"), cutoff);
    let mut stdout = build(&msgs, &label, a.flags[3]).join("\n");
    stdout.push('\n');
    if a.flags[2] {
        return outcome(stdout, String::new(), 0);
    }
    let body = format!("{{\"last_wake\": \"{}\"}}", iso(now));
    let wrote = fs::create_dir_all(&inbox.dir).and_then(|()| fs::write(&state_path, body));
    match wrote {
        Ok(()) => outcome(stdout, String::new(), 0),
        Err(e) => {
            let err = format!("{PROG}: {}: {e}\n", state_path.display());
            outcome(stdout, err, 1)
        }
    }
}

/// `parse_ts`: `calendar.timegm(time.strptime(text, "%Y-%m-%dT%H:%M:%SZ"))`.
fn parse_ts(text: &str) -> Option<f64> {
    let (us, _) = crate::pystrptime::strptime(text, "%Y-%m-%dT%H:%M:%SZ")?;
    // Whole seconds: the format has no fraction, so the division is exact.
    Some(us as f64 / 1e6)
}

/// `json.load(f).get("last_wake")`; a missing, bad or non-string value is none.
fn last_wake(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.get("last_wake")?.as_str().map(str::to_owned)
}

/// The queue's messages with a `ts` after `cutoff`, oldest first; a missing
/// file, a bad line or a bad `ts` is skipped.
fn since_cutoff(path: &Path, cutoff: f64) -> Vec<Map<String, Value>> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    // Text mode: universal newlines.
    let text = String::from_utf8_lossy(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    text.split('\n')
        .filter_map(|line| serde_json::from_str::<Map<String, Value>>(line).ok())
        .filter(|m| {
            let ts = m.get("ts").and_then(Value::as_str).and_then(parse_ts);
            ts.is_some_and(|t| t > cutoff)
        })
        .collect()
}

/// `build(msgs, since_label, show_all)`: the digest lines, head first.
///
/// One message is one line: its text and every sender field carry no
/// control character and no `[`/`]` (#13300).
/// Test: `digest_matches_python_goldens`,
/// `build_renders_forged_panel_text_safely`,
/// `build_one_message_is_one_line_without_control_characters`.
pub fn build(msgs: &[Map<String, Value>], since_label: &str, show_all: bool) -> Vec<String> {
    let or = |s: String, d: &str| if s.is_empty() { d.to_owned() } else { s };
    let mut wakes = Vec::new();
    // (session, kind) -> (count, last text), in first-seen order.
    let mut holds: Vec<((String, String), (usize, String))> = Vec::new();
    let mut held_n = 0;
    for m in msgs {
        // #13300: every sender field through `line_text` (one line, `[`/`]`
        // as parens), the kind through `render_kind`, and an owner-panel row
        // as its fixed tag line (`row_text`), as at Architect pin `68c0cfcddf`.
        let s = line_text(&or(field(m, "session"), "?"));
        if pm_message_wakes(m) {
            let mut bits = vec![render_kind(m.get("kind"))];
            let pr = field(m, "pr");
            if !pr.is_empty() {
                bits.push(line_text(&format!("PR#{pr}")));
            }
            let head = field(m, "head");
            if !head.is_empty() {
                bits.push(line_text(&head).chars().take(10).collect());
            }
            wakes.push(format!(
                "{s:<13} WAKE {}; {}",
                bits.join(" "),
                row_text(m, false)
            ));
            continue;
        }
        held_n += 1;
        let key = (s, render_kind(m.get("kind")));
        let text = row_text(m, false);
        match holds.iter_mut().find(|(k, _)| *k == key) {
            Some((_, (n, t))) => {
                *n += 1;
                *t = text;
            }
            None => holds.push((key, (1, text))),
        }
    }
    let held = holds
        .into_iter()
        .map(|((s, k), (n, t))| format!("{s:<13} held {n} {k} (last: \"{t}\")"));
    let head = format!(
        "DIGEST since {since_label} ({held_n} held, {} woke)",
        wakes.len()
    );
    let mut body: Vec<String> = wakes
        .into_iter()
        .chain(held)
        .map(|ln| ln.chars().take(MAX_WIDTH).collect())
        .collect();
    let room = MAX_LINES - 1;
    if !show_all && body.len() > room {
        let extra = body.len() - (room - 1);
        body.truncate(room - 1);
        body.push(format!("+{extra} more, run with --all"));
    }
    let mut out = vec![head];
    out.extend(body);
    out
}
