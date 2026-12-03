//! `task_tag.py`'s relay side: `mode`, `log_miss`, `relay_check` and the
//! `relay-check` / `has-tag` command line.
//!
//! Why: a task-assign relay carries a `Task: <id>` token; in refuse mode one
//! without it is refused, in warn mode it is logged and sent.
//! What: [`mode`], [`log_miss`] (one line to `<shadow>/task-compliance.jsonl`,
//! #12293: the trial store only), [`relay_check`] and [`main`]. The voice
//! relay marker is `[<owner> via Codex`, the owner being the config's
//! `owner_name` (#12471: the frozen script names one person; an unset name
//! marks no relay as voice).
//! Departure: a compliance line that cannot be written is reported in
//! [`Check::log_error`] (the script dropped it); the relay verdict is the
//! same either way.
//! Test: `tag_relay_matches_python`, `tag_relay_log_failure_is_reported`,
//! `cli_task_tag_voice_marker_is_the_configured_owner`.
// #12293: W3d2, the task_tag remainder.

use std::path::Path;

use super::drive_io::{append_lines, gm_iso};
use super::shadow::ShadowRoot;
use super::tag_pulse::has_task;
use crate::il::json::obj;
use crate::pystr::lstrip;

/// `relay-check`'s exit for an explicit refusal.
pub const REFUSE_EXIT: i32 = 3;

/// `mode(override)`: the override, `$TASK_TAG_MODE`, then the one word in
/// `<checkout>/local/task-mode`; `warn` otherwise.
pub fn mode(over: Option<&str>, env: Option<&str>, checkout: &Path) -> &'static str {
    let pick = |w: &str| ["warn", "refuse"].into_iter().find(|m| *m == w);
    if let Some(m) = over.and_then(pick).or_else(|| env.and_then(pick)) {
        return m;
    }
    std::fs::read_to_string(checkout.join("local").join("task-mode"))
        .ok()
        .and_then(|w| pick(w.trim()))
        .unwrap_or("warn")
}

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

/// `VOICE_RE`: `[<owner> via Codex` anywhere in `text`; never with no owner.
pub fn is_voice(text: &str, owner: &str) -> bool {
    !owner.is_empty() && text.contains(&format!("[{owner} via Codex"))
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
    /// `--no-task`.
    pub no_task: bool,
    /// `--session`.
    pub session: &'a str,
    /// The owner's name in the voice-relay marker (`owner_name`).
    pub owner: &'a str,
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

/// Why: only a task-assign relay with no task token is a miss.
/// What: `relay_check(text, kind, urgent, no_task, session)` with the mode
/// resolved by the caller; urgent, voice and other kinds pass silently.
/// Test: `tag_relay_matches_python`, `tag_relay_log_failure_is_reported`.
pub fn relay_check(r: &Relay<'_>, mode: &str, shadow: &ShadowRoot, now: f64) -> Check {
    let pass = Check {
        code: 0,
        msg: String::new(),
        log_error: None,
    };
    if r.urgent
        || is_voice(r.text, r.owner)
        || lstrip(r.text).starts_with("URGENT")
        || r.kind != "task-assign"
    {
        return pass;
    }
    if r.no_task || has_task(r.text) {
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

const USAGE: &str = "usage: task_tag.py [-h] {relay-check,has-tag} ...";

/// Why: `task_tag.py relay-check|has-tag`, as `trusty-architect-tasks task-tag`.
/// What: `has-tag TEXT` exits 0 or 1; `relay-check [--kind K] [--urgent]
/// [--no-task] [--session S] TEXT` prints its message to stderr and exits
/// [`REFUSE_EXIT`] on a refusal, else 0. Returns `(stderr, exit)`. The mode
/// reads `TASK_TAG_MODE` from `env`; the voice marker's owner is the config's
/// `owner_name`, and a config that does not load exits 1 (a relay sends on
/// any exit but 3).
/// Test: `tag_relay_matches_python`, `cli_task_tag_voice_marker_is_the_configured_owner`.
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
            // #12471: the owner's name comes from the config, never a constant.
            let owner = match crate::architect_config::load(checkout, env) {
                Ok(c) => c.owner_name,
                Err(e) => return (format!("task_tag: architect_config: {e}\n"), 1),
            };
            r.owner = &owner;
            let env_mode = env("TASK_TAG_MODE");
            let c = relay_check(&r, mode(None, env_mode.as_deref(), checkout), shadow, now);
            let mut err = String::new();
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
