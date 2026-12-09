//! `task_tag.py`'s relay side: `log_miss`, `relay_check` and the
//! `relay-check` / `has-tag` command line.
//!
//! Why: a task-assign relay carries a `Task: <id>` token with an Intent
//! Ledger id; in refuse mode one without it is refused, in warn mode it is
//! logged and sent (#12897).
//! What: [`log_miss`] (one line to `<shadow>/task-compliance.jsonl`, #12293:
//! the trial store only), [`relay_check`] and [`main`]. The mode comes from
//! `[pm] task_ref_mode` in tm's config.toml (`tag_mode`). Exemption is by flag
//! only: `--urgent`, `--no-task` (a framework cue) and `--owner` (an
//! owner-origin relay). The text is never read for an exemption (#12897
//! removed the voice-marker and `URGENT` text scans).
//! Departure: a compliance line that cannot be written is reported in
//! [`Check::log_error`] (the script dropped it); the relay verdict is the
//! same either way.
//! Test: `tag_relay_matches_python`, `tag_relay_log_failure_is_reported`,
//! `tag_relay_cli_mode_comes_from_the_config_only`.
// #12293: W3d2, the task_tag remainder.

use std::path::Path;

use super::drive_io::{append_lines, gm_iso};
use super::shadow::ShadowRoot;
use super::tag::{TaskAnchor, task_ref};
use super::tag_mode::read_mode;
use super::tag_pulse::has_task;
use crate::il::json::obj;

/// `relay-check`'s exit for an explicit refusal.
pub const REFUSE_EXIT: i32 = 3;

/// `log_miss(kind, reason, who)` at `now`, into the trial store.
///
/// # Errors
/// The append failure.
pub fn log_miss(
    shadow: &ShadowRoot,
    kind: &str,
    reason: &str,
    who: &str,
    now: f64,
) -> Result<(), String> {
    let rec = obj([
        ("ts", gm_iso(now).into()),
        ("kind", kind.into()),
        ("who", who.into()),
        ("reason", reason.into()),
    ]);
    append_lines(&shadow.task_compliance(), &[rec.dump_spaced()])
}

/// One relay's inputs.
#[derive(Debug, Clone, Default)]
pub struct Relay<'a> {
    /// The relay text.
    pub text: &'a str,
    /// `--kind`.
    pub kind: &'a str,
    /// `--urgent`.
    pub urgent: bool,
    /// `--no-task`: a framework cue.
    pub no_task: bool,
    /// `--session`.
    pub session: &'a str,
    /// `--owner`: the owner's own words, relayed (#12897).
    pub from_owner: bool,
}

/// [`relay_check`]'s verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// 0 send, 1 refused.
    pub code: i32,
    /// The stderr line (empty when silent).
    pub msg: String,
    /// The compliance line that could not be written.
    pub log_error: Option<String>,
}

/// Why: only a task-assign relay with no ledger task token is a miss.
/// What: `relay_check(text, kind, urgent, no_task, session, owner)` with the
/// mode resolved by the caller. `--urgent`, `--no-task`, `--owner` and every
/// kind but `task-assign` pass silently; otherwise the text passes when
/// `task_ref` finds a `Task: <id>` token (`TaskAnchor::Token`), so a
/// dashboard id (`T93`) or a goal id is a miss (#12897).
/// Test: `tag_relay_matches_python`, `tag_relay_log_failure_is_reported`.
pub fn relay_check(r: &Relay<'_>, mode: &str, shadow: &ShadowRoot, now: f64) -> Check {
    let pass = Check {
        code: 0,
        msg: String::new(),
        log_error: None,
    };
    // #12897: exempt by flag only, never by the text.
    if r.urgent || r.no_task || r.from_owner || r.kind != "task-assign" {
        return pass;
    }
    if task_ref(r.text, TaskAnchor::Token).is_some() {
        return pass;
    }
    let log_error = log_miss(
        shadow,
        "relay",
        "task-assign relay without a Task token",
        r.session,
        now,
    )
    .err();
    let msg =
        "relay has no 'Task: <id>' token (task-assign relays carry one; --no-task to override)";
    let (code, word) = if mode == "refuse" {
        (1, "REFUSED")
    } else {
        (0, "WARN")
    };
    Check {
        code,
        msg: format!("{word}: {msg}"),
        log_error,
    }
}

const USAGE: &str = "usage: task_tag.py [-h] {relay-check,has-tag,mode} ...";

/// Why: `task_tag.py mode`, which `relay.sh` asks when `relay-check` itself
/// fails, so warn sends and refuse types nothing (#12897).
/// What: `None` unless `args` starts with `mode`; then `(stdout, stderr,
/// exit)`: the mode and a newline, the mode's notes, 0. An extra argument is
/// the usage error, exit 2.
/// Test: `tag_relay_cli_mode_comes_from_the_config_only`.
pub fn mode_verb(
    args: &[String],
    env: crate::architect_config::Env<'_>,
    checkout: &Path,
) -> Option<(String, String, i32)> {
    if args.first().map(String::as_str) != Some("mode") {
        return None;
    }
    if let Some(extra) = args.get(1) {
        let err = format!("{USAGE}\ntask_tag.py: error: unrecognized arguments: {extra}\n");
        return Some((String::new(), err, 2));
    }
    let read = read_mode(env, checkout);
    let err: String = read.notes.iter().map(|n| format!("{n}\n")).collect();
    Some((format!("{}\n", read.mode), err, 0))
}

/// Why: `task_tag.py relay-check|has-tag`, as `trusty-architect-tasks task-tag`.
/// What: `has-tag TEXT` exits 0 or 1; `relay-check [--kind K] [--urgent]
/// [--no-task] [--owner] [--session S] TEXT` prints the mode's notes (a
/// removed setting, a broken config; `tag_mode::read_mode`) and then its
/// message to stderr, and exits [`REFUSE_EXIT`] on a refusal, else 0.
/// Returns `(stderr, exit)`. `relay.sh` types nothing on exit 3, and on any
/// other non-zero exit types nothing in refuse mode.
/// Test: `tag_relay_matches_python`, `tag_relay_cli_mode_comes_from_the_config_only`.
pub fn main(
    args: &[String],
    env: crate::architect_config::Env<'_>,
    checkout: &Path,
    shadow: &ShadowRoot,
    now: f64,
) -> (String, i32) {
    let usage = |m: &str| (format!("{USAGE}\ntask_tag.py: error: {m}\n"), 2);
    match args.first().map(String::as_str) {
        Some("has-tag") => match &args[1..] {
            [t] => (String::new(), if has_task(t) { 0 } else { 1 }),
            _ => usage("has-tag takes one TEXT"),
        },
        Some("relay-check") => {
            let mut r = Relay::default();
            let mut text = None;
            let mut i = 1;
            while i < args.len() {
                let a = args[i].as_str();
                match a {
                    "--urgent" => r.urgent = true,
                    "--no-task" => r.no_task = true,
                    "--owner" => r.from_owner = true,
                    "--kind" | "--session" => {
                        i += 1;
                        let Some(v) = args.get(i) else {
                            return usage(&format!("argument {a}: expected one argument"));
                        };
                        if a == "--kind" {
                            r.kind = v
                        } else {
                            r.session = v
                        }
                    }
                    _ if text.is_none() && !a.starts_with("--") => text = Some(a),
                    _ => return usage(&format!("unrecognized arguments: {a}")),
                }
                i += 1;
            }
            let Some(t) = text else {
                return usage("the following arguments are required: text");
            };
            r.text = t;
            // #12897: the one setting, `[pm] task_ref_mode`; removed ones are named.
            let read = read_mode(env, checkout);
            let c = relay_check(&r, read.mode, shadow, now);
            let mut err = String::new();
            for note in &read.notes {
                err.push_str(note);
                err.push('\n');
            }
            if let Some(e) = &c.log_error {
                err.push_str(&format!("task_tag: compliance log not written: {e}\n"));
            }
            if !c.msg.is_empty() {
                err.push_str(&c.msg);
                err.push('\n');
            }
            (err, if c.code == 1 { REFUSE_EXIT } else { c.code })
        }
        _ => usage("argument verb: invalid choice"),
    }
}
