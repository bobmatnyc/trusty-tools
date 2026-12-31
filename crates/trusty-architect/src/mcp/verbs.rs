//! The Architect side of `architect-mcp.py`: `reply`, `show`, `list`, `ack` (#12300 W4c).
//!
//! Why: the Architect answers an outside agent with `reply` (the row the
//! agent's `architect_get_reply` reads, then the ack), reads a full body with
//! `show`, and clears MCP messages it will not answer with `ack`. Each
//! refusal is a `sys.exit(<text>)`: the text on stderr, exit 1.
//! What: [`reply`] (`reply_cmd`: id and length checks, the same text again
//! is a no-op, a changed second reply is a follow-up, the reply row appended
//! FIRST, then `pm_cursor.ack`; a `tm-` sender gets the pane-pointer line),
//! [`show`] (`show_cmd`: `mcp-messages.jsonl`, then the
//! queue), [`list`] (`list_cmd`: one line per MCP message, filtered by
//! `--unread`, `--kind`, `--older-than`) and [`ack`] (`ack_cmd`: acks with
//! `no_reply_needed`, so no reply row is written).
//! Divergence: a replies file that cannot be read, or is not UTF-8, ends a
//! `reply` with the traceback's last line, exit 1, as in the script, but
//! a `pm-acks.jsonl` that is not UTF-8 is read lossily (the inbox port's
//! reader), where the script raises.
//! Test: the `reply-*`, `show-*`, `list-*` and `ack-*` recordings.

use std::path::Path;

use super::tools::append;
use super::{Deps, MIN_REPLY, id_ok};
use crate::classify::alerts::iso;
use crate::inbox::cursor::{Inbox, Message, text_lines};
use crate::poller::row_text::{line_text, render_kind_py, render_ts, row_text_py};
use crate::profiles::odict::{as_str, dict, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{collapse_space, strip};
use crate::pyval::{get, py_str, truthy};
use crate::writers::{Outcome, errno_text, os_error, outcome};

/// `sys.exit(msg)`.
fn exit_msg(msg: String) -> Outcome {
    outcome(String::new(), format!("{msg}\n"), 1)
}

/// `print(line)`.
fn printed(line: String) -> Outcome {
    outcome(format!("{line}\n"), String::new(), 0)
}

/// `str(d.get(k))`: `None` for a missing key.
fn field(v: &PyValue, k: &str) -> String {
    get(v, k).map_or_else(|| "None".to_owned(), py_str)
}

/// `strptime` of a row's `ts` in the UTC stamp shape, as seconds since the epoch.
pub(super) fn unix_ts(ts: Option<&PyValue>) -> Option<f64> {
    crate::pystrptime::strptime(as_str(ts)?, "%Y-%m-%dT%H:%M:%SZ")
        .map(|(micros, _)| micros as f64 / 1e6)
}

/// Every reply already written for `mid`, oldest first: when (`None` for a
/// `ts` that is missing or malformed) and `str(r.get("text") or "")`. `Err` is
/// the crash text of an unreadable file.
// #14516: a reply's position here is the `n` of its event id.
pub(super) fn stored_replies(path: &Path, mid: &str) -> Result<Vec<(Option<f64>, String)>, String> {
    let rows = stored_replies_where(path, |id| id == mid)?;
    Ok(rows.into_iter().map(|(_, at, t)| (at, t)).collect())
}

/// [`stored_replies`] for every message id that `wanted` accepts, with that id, in one read.
/// Test: `linked_messages_get_one_text_once`, `the_hook_block_grows_linearly_with_the_inbox`.
pub(super) fn stored_replies_where(
    path: &Path,
    wanted: impl Fn(&str) -> bool,
) -> Result<Vec<(String, Option<f64>, String)>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(os_error(&e, &path.to_string_lossy())),
    };
    let Ok(t) = String::from_utf8(bytes) else {
        return Err("UnicodeDecodeError: 'utf-8' codec can't decode the replies file".to_owned());
    };
    Ok(crate::writers::universal_newlines(t)
        .split('\n')
        .filter_map(|l| loads(l).ok())
        .filter_map(|v| {
            let id = as_str(get(&v, "id")).filter(|id| wanted(id))?.to_owned();
            let t = get(&v, "text")
                .filter(|t| truthy(t))
                .map_or_else(String::new, py_str);
            Some((id, unix_ts(get(&v, "ts")), t))
        })
        .collect())
}

/// Why: `reply_cmd(mid, text, force)`; the Architect's answer to an outside agent.
/// What: as the module doc says. The same text again (compared stripped)
/// prints `already replied`, writes no row and acks nothing, exit 0; the
/// stored row already holds that answer, so none is lost. Every refusal
/// (bad id, short text, unknown id, unreadable replies file) still exits 1.
/// Test: `reply-ok-pane-pointer`, `reply-short`, `reply-second`, `reply-force`,
/// `reply-identical`, `reply-unknown`, `reply-bad-id`,
/// `a_changed_second_reply_is_a_follow_up_and_the_same_text_writes_nothing`.
pub fn reply(mid: &str, body: &str, force: bool, d: &Deps<'_>, inbox: &Inbox) -> Outcome {
    if !id_ok(mid) {
        return exit_msg("architect-mcp: id must be the 12-hex message id".to_owned());
    }
    if strip(body).chars().count() < MIN_REPLY && !force {
        return exit_msg(format!(
            "architect-mcp: reply under {MIN_REPLY} characters refused; write a real answer (or --force)"
        ));
    }
    let replies = inbox.path("mcp-replies.jsonl");
    // #13503: a second reply is a follow-up, not a refusal (Architect
    // ed5ef9b910, IN0077); only the same text again is a no-op. The file is
    // read even with --force, as the script does, so a bad file still crashes.
    let earlier = match stored_replies(&replies, mid) {
        Ok(earlier) => earlier,
        Err(crash) => return exit_msg(crash),
    };
    let want = strip(body);
    if !force && earlier.iter().any(|(_, t)| strip(t) == want) {
        return printed(format!(
            "already replied {mid}: identical text, nothing written"
        ));
    }
    let follow_up = if earlier.is_empty() {
        ""
    } else {
        " (follow-up)"
    };
    let msgs = inbox.messages();
    let Some(msg) = msgs.iter().find(|m| m.id == mid) else {
        return exit_msg(format!(
            "architect-mcp: unknown message id {mid}; no reply written"
        ));
    };
    let now = d.clock.now_unix();
    let row = dict(vec![
        ("ts", text(&iso(now))),
        ("id", text(mid)),
        ("from", text("architect")),
        ("text", text(body)),
    ]);
    if let Err(crash) = append(&replies, &row) {
        return exit_msg(crash);
    }
    let acks = inbox.path("pm-acks.jsonl").to_string_lossy().into_owned();
    let mut status = match inbox.ack(&[mid.to_owned()], "replied via architect-mcp", now, false) {
        Ok(Ok(_)) => format!("replied and acked {mid}{follow_up}"),
        Ok(Err(e)) => format!("replied {mid}; ack NOT written: {e}{follow_up}"),
        Err(e) => format!(
            "replied {mid}; ack NOT written: {}{follow_up}",
            errno_text(&e, &acks)
        ),
    };
    let sender = msg
        .field("sender")
        .filter(|s| truthy(s))
        .map_or_else(String::new, py_str);
    if sender.starts_with("tm-") {
        // A reply alone does not wake an idle PM.
        status.push_str(&format!("\npane pointer needed: {sender}"));
    }
    printed(status)
}

/// Why: `show_cmd(mid)`; the full body the queue line may have cut.
/// What: the first line of `mcp-messages.jsonl`, then of `pm-messages.jsonl`,
/// whose `id` (or, with no `id` key, `sha1(line)[:12]`) is `mid`. Every
/// field renders through the #13300 rules (`poller::row_text`).
/// Test: `show-body-store`, `show-queue-fallback`, `show-unknown`,
/// `show_and_list_render_forged_panel_text_safely`,
/// `show_keeps_newlines_but_drops_other_control_characters`,
/// `show_and_list_render_ts_kind_and_sender`.
pub fn show(mid: &str, inbox: &Inbox) -> Outcome {
    for name in ["mcp-messages.jsonl", "pm-messages.jsonl"] {
        let Ok(bytes) = std::fs::read(inbox.path(name)) else {
            continue;
        };
        for line in text_lines(&bytes) {
            let Ok(m @ PyValue::Dict(_)) = loads(&line) else {
                continue;
            };
            let hit = match get(&m, "id") {
                Some(v) => matches!(v, PyValue::Str(s) if s == mid),
                None => crate::sha1::sha1_hex(line.as_bytes()).get(..12) == Some(mid),
            };
            if hit {
                // #13300: ISO ts or `?`, a one-line sender, `kind?` for an
                // odd kind; the body keeps `\n` and `\t`, drops other
                // controls, and an owner-panel row shows its tag line.
                return printed(format!(
                    "id={mid} ts={} sender={} kind={}\n{}",
                    render_ts(as_str(get(&m, "ts"))),
                    line_text(&field(&m, "sender")),
                    render_kind_py(get(&m, "kind")),
                    row_text_py(&m, true)
                ));
            }
        }
    }
    outcome(
        String::new(),
        format!("architect-mcp: unknown message id {mid}\n"),
        1,
    )
}

/// `_orig_kinds()`: id -> the kind as the sender wrote it; the last row wins.
fn orig_kinds(inbox: &Inbox) -> Vec<(String, PyValue)> {
    let mut out: Vec<(String, PyValue)> = Vec::new();
    let Ok(bytes) = std::fs::read(inbox.path("mcp-messages.jsonl")) else {
        return out;
    };
    for line in text_lines(&bytes) {
        let Ok(m) = loads(&line) else { continue };
        let (Some(PyValue::Str(id)), Some(kind)) = (get(&m, "id"), get(&m, "kind")) else {
            continue;
        };
        match out.iter_mut().find(|(k, _)| k == id) {
            Some(slot) => slot.1 = kind.clone(),
            None => out.push((id.clone(), kind.clone())),
        }
    }
    out
}

/// `pm_cursor._age(m, now)` in seconds: 0 for a missing or unparsable `ts`.
fn age(m: &Message, now: f64) -> f64 {
    unix_ts(m.field("ts")).map_or(0.0, |ts| now - ts)
}

/// Why: `list_cmd(unread, kind, older_than)`; the Architect's view of the MCP channel.
/// What: `id ts sender kind text80` per MCP message in queue order; nothing
/// printed for an empty list.
/// Test: `list-all`, `list-unread`, `list-kind`, `list-older-than`,
/// `show_and_list_render_forged_panel_text_safely`,
/// `show_and_list_render_ts_kind_and_sender`.
pub fn list(
    unread: bool,
    kind: Option<&str>,
    older_than: Option<f64>,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Outcome {
    let now = d.clock.now_unix();
    let done = inbox.acked_ids();
    let orig = orig_kinds(inbox);
    let mut lines = Vec::new();
    for m in inbox.messages() {
        if !m.is_mcp() || (unread && done.contains(&m.id)) {
            continue;
        }
        let k = orig
            .iter()
            .find(|(id, _)| *id == m.id)
            .map(|(_, v)| v)
            .filter(|v| truthy(v))
            .or_else(|| m.field("kind"));
        if let Some(want) = kind.filter(|w| !w.is_empty()) {
            let is = |v: Option<&PyValue>| matches!(v, Some(PyValue::Str(s)) if s == want);
            if !is(k) && !is(m.field("kind")) {
                continue;
            }
        }
        if older_than.is_some_and(|o| age(&m, now) / 60.0 <= o) {
            continue;
        }
        // #13300: the text is `row_text` (an owner-panel row shows its tag
        // line), the sender one line, the kind `kind?` and the ts `?` when
        // they do not match their pattern.
        let t: String = collapse_space(&row_text_py(&m.msg, false))
            .chars()
            .take(80)
            .collect();
        let who = m
            .field("sender")
            .filter(|s| truthy(s))
            .or_else(|| m.field("session"))
            .map_or_else(|| "None".to_owned(), py_str);
        let who = line_text(&who);
        let kind_orig = render_kind_py(k);
        let ts = render_ts(as_str(m.field("ts")));
        lines.push(format!("{} {ts} {who} {kind_orig} {t}", m.id));
    }
    if lines.is_empty() {
        return outcome(String::new(), String::new(), 0);
    }
    printed(lines.join("\n"))
}

/// Why: `ack_cmd(ids, note)`; marks MCP messages read without answering them.
/// What: refuses an id that is not 12 hex digits, then `ack(ids, note,
/// no_reply_needed=True)`; prints `acked N of M (no reply sent)`.
/// Test: `ack-ok`, `ack-bad-id`, `ack-unknown`.
pub fn ack(ids: &[String], note: &str, d: &Deps<'_>, inbox: &Inbox) -> Outcome {
    let bad: Vec<&str> = ids
        .iter()
        .filter(|i| !id_ok(i))
        .map(String::as_str)
        .collect();
    if !bad.is_empty() {
        return exit_msg(format!(
            "architect-mcp: id must be the 12-hex message id: {}",
            bad.join(" ")
        ));
    }
    let acks = inbox.path("pm-acks.jsonl").to_string_lossy().into_owned();
    match inbox.ack(ids, note, d.clock.now_unix(), true) {
        Ok(Ok(done)) => {
            let mut distinct: Vec<&String> = Vec::new();
            for i in ids {
                if !distinct.contains(&i) {
                    distinct.push(i);
                }
            }
            printed(format!(
                "acked {} of {} (no reply sent)",
                done.len(),
                distinct.len()
            ))
        }
        Ok(Err(e)) => exit_msg(format!("architect-mcp: {e}")),
        Err(e) => exit_msg(format!("architect-mcp: {}", errno_text(&e, &acks))),
    }
}
