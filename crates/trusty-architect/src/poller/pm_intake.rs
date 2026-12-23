//! PM-message intake: `pm_intake.py`'s `poll_step`, the step that turns
//! `inbox/pm-messages.jsonl` into `pm_message` wake alerts.
//!
//! Why: the deployed `fleet-poll.py` raises `pm_message` from this queue every
//! cycle; the Rust poller had no step, so the shadow never raised one (MB1595).
//! What: [`pm_intake_alerts`] reads the lines added since `state["pm_offset"]`
//! (a smaller file restarts at 0; a partial last line waits), marks a repeat of
//! `(session, kind, pr, head, text)` (an `owner-panel` row: its `row_id`,
//! #13300) inside [`DEDUP_SECONDS`] as held, and
//! returns one `pm_message` alert, fingerprint `sha1(line)[:12]`, per message
//! [`pm_message_wakes`] wakes and no ack or reply already answers (an MCP
//! message whose id is in the inbox's `pm-acks.jsonl` or `mcp-replies.jsonl`
//! is held as [`ANSWERED`], #11826). A missing file is no alerts. The alert's
//! detail and session follow `architect_panel.py`'s shared-render rules
//! (`super::wake_render`, #13300).
//! [`pm_intake_step`] is the cycle's call (#12301 wire-2): outside a dry run
//! it appends one [`HeldRecord`] per held message to `triage.jsonl`, as the
//! prototype's `poll_step` does; a failed append keeps the offset and dedup
//! book as they were and is one `pm_intake` alert for the failing set.
//! Test: `shadow_reads_selftest_and_pm_messages_from_the_live_inbox`
//! (tests/shadow_parity_gaps.rs), `pm_intake_holds_repeats_and_waits_for_a_whole_line`,
//! `pm_intake_holds_an_mcp_message_already_acked_or_replied`,
//! `tests/pm_intake_wire2.rs`, `tests/cycle_pm_intake.rs`.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value};

use super::digest::pm_message_wakes;
// #13300: the shared-render rules of `architect_panel.py`.
use super::wake_render::{
    field_or, is_panel, panel_line, render, render_kind, render_session, take,
};
use crate::classify::alerts::iso;
use crate::classify::{Alert, alert};
use crate::error::TriageWriteError;
use crate::inbox::cursor::{Inbox, Message};
use crate::pyjson::to_python_json;
use crate::pyjson_load::loads;
use crate::sha1::sha1_hex;

/// A repeat of the same message inside this many seconds is held.
pub const DEDUP_SECONDS: f64 = 1800.0;

/// The held reason of an MCP message already acked or replied (#11826).
pub const ANSWERED: &str = "mcp message already acked or replied";

/// The held reason of a repeat inside [`DEDUP_SECONDS`].
const DUPLICATE: &str = "duplicate within 30 min";

/// One `triage.jsonl` row for a held PM message, in `pm_intake.step`'s key
/// order (#12301 wire-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldRecord {
    /// `iso(now)`.
    pub ts: String,
    /// `sha1(line)[:12]`.
    pub id: String,
    /// Always `pm_message`.
    pub kind: &'static str,
    /// The message's session, `""` when it has none.
    pub session: String,
    /// Always `log`: a held message wakes no one.
    pub decision: &'static str,
    /// Always `rule:pm_intake`.
    pub path: &'static str,
    /// The held kind (`ack`, `progress`, `fyi`), [`DUPLICATE`] or [`ANSWERED`].
    pub reason: String,
}

/// What the cycle's intake step found.
#[derive(Debug, Default)]
pub struct IntakeStep {
    /// The `pm_message` wake alerts.
    pub alerts: Vec<Alert>,
    /// One `pm_intake` alert when the held messages could not be logged.
    pub failing: Option<Alert>,
}

/// `pm_intake.py`'s `_answered`: true for an MCP-channel
/// message whose id has an ack row or a reply row. `ids` caches both id
/// lists for the call, read only when a wake candidate is MCP.
fn answered(line: &str, mid: &str, inbox: &Inbox, ids: &mut Option<Vec<String>>) -> bool {
    let Ok(msg) = loads(line) else {
        return false;
    };
    let id = mid.to_owned();
    if !(Message { id, msg }).is_mcp() {
        return false;
    }
    let ids = ids.get_or_insert_with(|| {
        let mut v = inbox.acked_ids();
        v.extend(inbox.replied_ids());
        v
    });
    ids.iter().any(|i| i == mid)
}

/// Python `str(v)` for a JSON value the message carries.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Null => "None".to_owned(),
        other => other.to_string(),
    }
}

/// Python `str(msg.get(k) or "")`: a falsy value reads as empty.
pub(crate) fn field(msg: &Map<String, Value>, k: &str) -> String {
    match msg.get(k) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(Value::Array(a)) if a.is_empty() => String::new(),
        Some(Value::Object(o)) if o.is_empty() => String::new(),
        Some(v) => py_str(v),
    }
}

/// `pm_intake_alerts(state, now, dry_run)`; in a dry run `log` gets one line
/// per held message, as the prototype prints them. `inbox` holds the ack and
/// reply files the answered check reads. Writes no file.
pub fn pm_intake_alerts(
    state: &mut Map<String, Value>,
    path: &Path,
    inbox: &Inbox,
    now: f64,
    dry_run: bool,
    log: &mut Vec<String>,
) -> Vec<Alert> {
    let (alerts, held) = read_step(state, path, inbox, now, log);
    if dry_run {
        log.extend(held_lines(&held));
    }
    alerts
}

/// `pm_intake.poll_step(state, alert, now, triage_path, dry_run)` for the cycle.
///
/// Why: the prototype logs every held PM message to `triage.jsonl`, the
/// record parity and the Architect read; the Rust cycle only logged them
/// (#12301 wire-2).
/// What: reads the queue as [`pm_intake_alerts`] does. A dry or shadow run
/// prints the held lines and writes nothing. Otherwise the held records are
/// appended to `triage`, one Python `json.dumps(ensure_ascii=False)` line
/// each. A failed append (see [`append_held`]) puts `pm_offset` and
/// `pm_seen` back as they were before the read, so the next cycle reads the
/// same messages and logs them then (the prototype keeps the advanced
/// offset and loses them); the wake alerts still return; the error is one
/// `poll.log` line and one `pm_intake` alert (fingerprint `triage`) on
/// `supervisor` for the failing set.
/// Test: `triage_records_match_python_goldens`,
/// `unwritable_triage_log_fails_open_and_keeps_the_offset`,
/// `torn_triage_log_tail_is_ended_and_the_cycle_advances`,
/// `dry_and_shadow_cycles_write_no_triage_and_no_state`.
#[allow(clippy::too_many_arguments)]
pub fn pm_intake_step(
    state: &mut Map<String, Value>,
    path: &Path,
    inbox: &Inbox,
    triage: &Path,
    supervisor: &str,
    now: f64,
    dry_run: bool,
    log: &mut Vec<String>,
) -> IntakeStep {
    let before = ["pm_offset", "pm_seen"].map(|k| state.get(k).cloned());
    let (alerts, held) = read_step(state, path, inbox, now, log);
    let mut out = IntakeStep {
        alerts,
        failing: None,
    };
    if dry_run {
        log.extend(held_lines(&held));
        return out;
    }
    if held.is_empty() {
        return out;
    }
    if let Err(e) = append_held(triage, &held) {
        // #12301: the messages were not recorded, so the read did not happen.
        for (k, v) in ["pm_offset", "pm_seen"].into_iter().zip(before) {
            match v {
                Some(v) => state.insert(k.to_owned(), v),
                None => state.remove(k),
            };
        }
        log.push(format!("pm intake triage ERROR {e}"));
        let detail = format!(
            "pm_intake could not log {} held PM message(s); the queue offset is kept \
             and the next cycle reads them again: {e}",
            held.len()
        );
        out.failing = Some(alert("pm_intake", "triage", &detail, supervisor, "", now));
    }
    out
}

/// The dry run's `  pm-message held (<session>): <reason>` lines.
fn held_lines(held: &[HeldRecord]) -> impl Iterator<Item = String> + '_ {
    held.iter()
        .map(|r| format!("  pm-message held ({}): {}", r.session, r.reason))
}

/// Appends `held` to `path`, one Python-shaped JSON line each, in one write.
///
/// A file whose last byte is not a newline (a write cut short, e.g. by a
/// full disk) first gets a `\n`, in the same write: the torn line stays one
/// unparseable line and every new record parses on its own line.
///
/// # Errors
/// [`TriageWriteError::Io`] when the file cannot be opened, read or written
/// (a directory, no permission, a full disk).
pub fn append_held(path: &Path, held: &[HeldRecord]) -> Result<(), TriageWriteError> {
    let io = |source| TriageWriteError::Io {
        path: path.to_owned(),
        source,
    };
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .read(true)
        .open(path)
        .map_err(io)?;
    let len = f.metadata().map_err(io)?.len();
    let mut text = String::new();
    if len > 0 {
        let mut last = [0u8; 1];
        f.seek(SeekFrom::Start(len - 1)).map_err(io)?;
        f.read_exact(&mut last).map_err(io)?;
        // #12301: end a torn tail rather than refuse it, so one partial write
        // does not stall every later cycle (`pm_intake.py` glued onto it).
        if last[0] != b'\n' {
            text.push('\n');
        }
    }
    for r in held {
        text.push_str(&to_python_json(r, false)?);
        text.push('\n');
    }
    // O_APPEND: the write lands at the end whatever the read position.
    f.write_all(text.as_bytes()).map_err(io)
}

/// `pm_intake.step`: the wake alerts and the held records, the state
/// advanced past every whole line read.
fn read_step(
    state: &mut Map<String, Value>,
    path: &Path,
    inbox: &Inbox,
    now: f64,
    log: &mut Vec<String>,
) -> (Vec<Alert>, Vec<HeldRecord>) {
    // Only a missing file reads as empty; any other error keeps the offset,
    // as the prototype's step does (a reset to 0 would replay the queue).
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            log.push(format!("pm intake ERROR {e}"));
            return (Vec::new(), Vec::new());
        }
    };
    let size = bytes.len() as u64;
    let mut off = state.get("pm_offset").and_then(Value::as_u64).unwrap_or(0);
    if size < off {
        off = 0;
    }
    let (mut out, mut held) = (Vec::new(), Vec::new());
    if size > off {
        let chunk = &bytes[off as usize..];
        let end = chunk.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        off += end as u64;
        let mut seen = state
            .get("pm_seen")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut answered_ids = None;
        let text = String::from_utf8_lossy(&chunk[..end]).into_owned();
        for line in crate::pystr::splitlines(&text) {
            let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            // #13300: an owner-panel row is keyed by its row_id, so a repeated
            // owner text with a new row_id wakes and is never held.
            let key = if is_panel(&msg) {
                format!("owner-panel|{}", field_or(&msg, "row_id", line))
            } else {
                ["session", "kind", "pr", "head", "text"]
                    .map(|k| field(&msg, k))
                    .join("|")
            };
            let last = seen.get(&key).and_then(Value::as_f64).unwrap_or(0.0);
            let dup = now - last < DEDUP_SECONDS;
            if !dup {
                seen.insert(key, Value::from(now));
            }
            let session = field(&msg, "session");
            let mid = {
                let mut h = sha1_hex(line.as_bytes());
                h.truncate(12);
                h
            };
            // #11826: Python's order: classify, the dedupe overrides it, then
            // a wake already acked or replied is held.
            // #12301: a held kind's reason is the kind, as `classify` says.
            let reason = if dup {
                Some(DUPLICATE.to_owned())
            } else if !pm_message_wakes(&msg) {
                Some(field(&msg, "kind"))
            } else if answered(line, &mid, inbox, &mut answered_ids) {
                Some(ANSWERED.to_owned())
            } else {
                None
            };
            if let Some(reason) = reason {
                held.push(HeldRecord {
                    ts: iso(now),
                    id: mid,
                    kind: "pm_message",
                    session,
                    decision: "log",
                    path: "rule:pm_intake",
                    reason,
                });
                continue;
            }
            // #13300: the alert's session is `render_session`, the held
            // record's stays the raw value, as `pm_intake.step` does.
            let detail = wake_detail(&msg, &mid);
            let shown = render_session(&session);
            out.push(alert("pm_message", &mid, &detail, &shown, "", now));
        }
        seen.retain(|_, t| t.as_f64().is_some_and(|t| now - t < DEDUP_SECONDS));
        state.insert("pm_seen".to_owned(), Value::Object(seen));
    }
    state.insert("pm_offset".to_owned(), Value::from(off));
    (out, held)
}

/// A wake alert's detail, as `pm_intake.step` renders it at Architect pin
/// `3422ecff`.
///
/// Why: a shared render must never carry text that imitates the owner
/// marker (#13300), and the Rust alert must match the prototype's bytes.
/// What: an owner-panel row is [`panel_line`] (the fixed tag and the task
/// id). Every other row is its origin tag (`[pm]`, or `[OUTSIDE MCP ...]`
/// for `source: mcp`), then `kind PR#n head: text`, every row-derived field
/// through [`render`] and the kind through [`render_kind`]. The panel row's
/// check status is the broker verifier's output, which this port does not
/// run, so the Rust line carries no status.
/// Test: `wake_alerts_match_python_render_goldens` (tests/pm_intake_wire2.rs),
/// `pm_intake_holds_repeats_and_waits_for_a_whole_line`.
fn wake_detail(msg: &Map<String, Value>, mid: &str) -> String {
    // #13300: the owner-panel row shows the fixed tag, never its text.
    if is_panel(msg) {
        return panel_line(msg, None);
    }
    // #13300: kind outside [a-z_-]{1,20} is `kind?`; [ and ] map to ( and ).
    let mut bits = vec![render_kind(msg.get("kind"))];
    let pr = field(msg, "pr");
    if !pr.is_empty() {
        bits.push(render(&format!("PR#{pr}")));
    }
    let head = field(msg, "head");
    if !head.is_empty() {
        bits.push(take(&render(&head), 10));
    }
    let text = render(&field(msg, "text"));
    if msg.get("source").and_then(Value::as_str) == Some("mcp") {
        let sender = take(&render(&field_or(msg, "sender", "?")), 64);
        format!(
            "[OUTSIDE MCP sender={sender}, not the owner; id {mid}] {}: {text}",
            bits.join(" ")
        )
    } else {
        // #13300: every non-MCP, non-panel wake starts with the [pm] tag.
        format!("[pm] {}: {text}", bits.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pm_intake_holds_repeats_and_waits_for_a_whole_line() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("pm-messages.jsonl");
        let done = r#"{"session": "tm-a", "kind": "done", "text": "x"}"#;
        fs::write(&path, format!("{done}\n{done}\n{{\"kind\": \"blocker\""))?;
        let (mut st, mut log) = (Map::new(), Vec::new());
        let inbox = Inbox {
            dir: dir.path().to_path_buf(),
        };
        let got = pm_intake_alerts(&mut st, &path, &inbox, 1.0e9, true, &mut log);
        assert_eq!(got.len(), 1, "the repeat is held");
        // #13300: the [pm] origin tag comes first.
        assert_eq!(got[0].detail, "[pm] done: x");
        assert_eq!(log, ["  pm-message held (tm-a): duplicate within 30 min"]);
        assert_eq!(st["pm_offset"], Value::from(2 * (done.len() as u64 + 1)));
        assert!(pm_intake_alerts(&mut st, &path, &inbox, 1.0e9 + 100.0, true, &mut log).is_empty());
        Ok(())
    }

    /// #11826: pm_intake.py `_answered`. Red on origin/main:
    /// the acked and the replied MCP messages both alerted.
    #[test]
    fn pm_intake_holds_an_mcp_message_already_acked_or_replied() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let lines = [
            r#"{"source": "mcp", "session": "mcp:a", "kind": "decision", "text": "acked"}"#,
            r#"{"session": "mcp:b", "kind": "decision", "text": "replied only"}"#,
            r#"{"source": "mcp", "session": "mcp:c", "kind": "decision", "text": "open"}"#,
            r#"{"session": "tm-a", "kind": "decision", "text": "a PM's own, acked"}"#,
        ];
        let id = |l: &str| sha1_hex(l.as_bytes())[..12].to_owned();
        let path = dir.path().join("pm-messages.jsonl");
        fs::write(&path, lines.map(|l| format!("{l}\n")).concat())?;
        let row = |l: &str| {
            format!(
                "{{\"ts\": \"x\", \"id\": \"{}\", \"outcome\": \"o\"}}\n",
                id(l)
            )
        };
        let acks = row(lines[0]) + &row(lines[3]);
        fs::write(dir.path().join("pm-acks.jsonl"), acks)?;
        fs::write(dir.path().join("mcp-replies.jsonl"), row(lines[1]))?;
        let (mut st, mut log) = (Map::new(), Vec::new());
        let inbox = Inbox {
            dir: dir.path().to_path_buf(),
        };
        let got = pm_intake_alerts(&mut st, &path, &inbox, 1.0e9, true, &mut log);
        let fps: Vec<&str> = got.iter().map(|a| a.fingerprint.as_str()).collect();
        // The unacked MCP message alerts; so does the acked non-MCP one.
        assert_eq!(fps, [id(lines[2]), id(lines[3])]);
        assert_eq!(ANSWERED, "mcp message already acked or replied");
        let want = [
            format!("  pm-message held (mcp:a): {ANSWERED}"),
            format!("  pm-message held (mcp:b): {ANSWERED}"),
        ];
        assert_eq!(log, want);
        Ok(())
    }

    /// #12301: a held kind's dry-run reason is the kind, as `classify` returns.
    #[test]
    fn held_kind_reason_is_the_kind() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("pm-messages.jsonl");
        fs::write(
            &path,
            "{\"session\": \"tm-a\", \"kind\": \"fyi\", \"text\": \"x\"}\n",
        )?;
        let (mut st, mut log) = (Map::new(), Vec::new());
        let inbox = Inbox {
            dir: dir.path().to_path_buf(),
        };
        assert!(pm_intake_alerts(&mut st, &path, &inbox, 1.0e9, true, &mut log).is_empty());
        assert_eq!(log, ["  pm-message held (tm-a): fyi"]);
        Ok(())
    }
}
