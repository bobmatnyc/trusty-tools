//! Escalation of unacked wake messages and the hook injection block: the writing half of `pm_cursor.py` (#12288).
//!
//! Why: the poller's wake once failed for a whole day with nothing shown;
//! unread wake messages must reach the Architect on every prompt, and a
//! message left 30+ minutes must reach the dashboard, 60+ minutes the owner.
//! What: [`escalate`] keeps ONE dashboard summary action for wake messages
//! unacked 30+ minutes (only those stamped since the first run and under
//! 24 h old), updated in place through the [`SummarySync`] seam, and
//! records push-due ids at 60+ minutes in `pm-escalation.json`; a failed
//! sync retries after 5 minutes; it never pushes. [`inject_block`] is the
//! hook text: the wake-failure line, every unreplied MCP message first, then
//! PM messages up to 10 lines in all (`+N more` counts the PM lines left
//! out), the PUSH DUE line, and the replies owed to Codex threads (#14516,
//! `mcp::owed`), the replies the hook of Codex refused (`mcp::refused`) and the missed scheduled runs (`mcp::missed`), which show with nothing unread too. [`DbCommandSync`] is the script's
//! `_dashboard_sync` over a dashboard-db command line.
//! Test: `inbox_cursor_matches_python_goldens` (the `escalate-*` and
//! `inject-*` cases), `summary_doc_matches_python_goldens`,
//! `inject_shows_every_mcp_line_over_the_cap`.

use super::cursor::{Inbox, Message, line, load_dict, save};
use crate::classify::alerts::iso;
use crate::mcp::missed::missed_lines;
use crate::mcp::owed::owed_lines;
use crate::mcp::refused::refused_lines;
use crate::poller::wake_render::render_session;
use crate::profiles::odict::{dict, get, pairs, text};
use crate::profiles::{RunReply, Runner};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::{dumps, py_str, repr, truthy};

/// `ESCALATE_SECS`.
pub const ESCALATE_SECS: f64 = 1800.0;
/// `PUSH_SECS`.
pub const PUSH_SECS: f64 = 3600.0;
/// `RETRY_SECS`.
pub const RETRY_SECS: f64 = 300.0;
/// `MAX_AGE_SECS`.
pub const MAX_AGE_SECS: f64 = 86_400.0;
/// `MIN_FREE_IDS`: never create the summary when fewer `A` ids are free.
pub const MIN_FREE_IDS: usize = 16;
/// `MAX_LINES`.
pub const MAX_LINES: usize = 10;

/// The dashboard side of an escalation: create, update or close the one summary action.
pub trait SummarySync {
    /// `_dashboard_sync(item_id, {count, oldest})`: the item id on success, `None` on any failure.
    fn sync(
        &self,
        item_id: Option<&str>,
        count: usize,
        oldest: Option<&Message>,
        now: f64,
    ) -> Option<String>;
}

fn stamp(m: &Message) -> Option<f64> {
    let ts = m
        .field("ts")
        .and_then(|v| crate::profiles::odict::as_str(Some(v)))?;
    let (us, _) = crate::pystrptime::strptime(ts, "%Y-%m-%dT%H:%M:%SZ")?;
    Some(us as f64 / 1e6)
}

/// `_age(m, now)`: seconds since the message's `ts`, `0.0` when it does not parse.
pub fn age(m: &Message, now: f64) -> f64 {
    stamp(m).map_or(0.0, |t| now - t)
}

fn py_float(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Int(PyInt::Small(i)) => Some(*i as f64),
        PyValue::Float(f) => Some(*f),
        PyValue::Bool(b) => Some(f64::from(u8::from(*b))),
        PyValue::Str(s) => crate::poller::pyfmt::py_float(s),
        _ => None,
    }
}

/// Python `==` on JSON values: `1 == 1.0 == True`, dicts compare without order.
fn py_eq(a: &PyValue, b: &PyValue) -> bool {
    let num = |v: &PyValue| match v {
        PyValue::Int(PyInt::Small(_)) | PyValue::Float(_) | PyValue::Bool(_) => py_float(v),
        _ => None,
    };
    match (a, b) {
        (PyValue::Dict(x), PyValue::Dict(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.iter().any(|(k2, v2)| k == k2 && py_eq(v, v2)))
        }
        (PyValue::List(x), PyValue::List(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        _ => match (num(a), num(b)) {
            (Some(p), Some(q)) => p == q,
            _ => a == b,
        },
    }
}

/// Why: `escalate(wake_unread, now)`; one summary item, never one per message, and no backlog flood.
/// What: as the module doc says; returns the state it holds after the call.
/// Test: the `escalate-*` golden cases.
///
/// # Errors
/// An I/O error while saving the state file.
pub(crate) fn escalate(
    wake: &[Message],
    now: f64,
    sync: &dyn SummarySync,
    state: &EscalationState,
) -> std::io::Result<PyValue> {
    let st = load_dict(&state.read);
    let since = get(&st, "since")
        .filter(|v| truthy(v))
        .and_then(py_float)
        .unwrap_or(now);
    let elig: Vec<&Message> = wake
        .iter()
        .filter(|m| stamp(m).is_some_and(|t| t >= since && now - t <= MAX_AGE_SECS))
        .collect();
    let late: Vec<&Message> = elig
        .iter()
        .copied()
        .filter(|m| age(m, now) >= ESCALATE_SECS)
        .collect();
    let mut due: Vec<(String, PyValue)> = get(&st, "push_due")
        .and_then(pairs)
        .unwrap_or(&[])
        .iter()
        .filter(|(k, _)| elig.iter().any(|m| &m.id == k))
        .cloned()
        .collect();
    for m in &elig {
        if age(m, now) >= PUSH_SECS && !due.iter().any(|(k, _)| *k == m.id) {
            due.push((
                m.id.clone(),
                dict(vec![("at", text(&iso(now))), ("pushed", PyValue::Null)]),
            ));
        }
    }
    let mut sid = get(&st, "summary_id").cloned().unwrap_or(PyValue::Null);
    let mut key = get(&st, "summary_key").cloned().unwrap_or(PyValue::Null);
    let mut retry_at = get(&st, "retry_at")
        .map_or(Some(0.0), py_float)
        .unwrap_or(0.0);
    let want: Vec<&str> = late.iter().map(|m| m.id.as_str()).collect();
    let first = PyValue::List(want.iter().take(1).map(|i| text(i)).collect());
    let want_key = format!("{}:{}", want.len(), repr(&first));
    if (!want.is_empty() || truthy(&sid)) && !py_eq(&text(&want_key), &key) && now >= retry_at {
        let item = truthy(&sid).then(|| py_str(&sid));
        match sync.sync(item.as_deref(), late.len(), late.first().copied(), now) {
            Some(res) => {
                sid = if want.is_empty() {
                    PyValue::Null
                } else {
                    text(&res)
                };
                key = if want.is_empty() {
                    PyValue::Null
                } else {
                    text(&want_key)
                };
            }
            None => retry_at = now + RETRY_SECS,
        }
    }
    let new = dict(vec![
        ("since", PyValue::Float(since)),
        ("summary_id", sid),
        ("summary_key", key),
        ("push_due", PyValue::Dict(due)),
        ("retry_at", PyValue::Float(retry_at)),
    ]);
    let old = PyValue::Dict(
        pairs(&new)
            .unwrap_or(&[])
            .iter()
            .map(|(k, _)| (k.clone(), get(&st, k).cloned().unwrap_or(PyValue::Null)))
            .collect(),
    );
    if !py_eq(&new, &old) {
        save(&state.write, &new)?;
    }
    Ok(new)
}

/// Where [`escalate`] reads and writes `pm-escalation.json`.
// #12291 W3c-5: the hook's live sources read the live file and write a shadow.
#[derive(Debug, Clone)]
pub struct EscalationState {
    /// The file the state is read from.
    pub read: std::path::PathBuf,
    /// The file the new state is saved to.
    pub write: std::path::PathBuf,
}

impl EscalationState {
    /// The script's own file, read and written in place.
    pub fn live(inbox: &Inbox) -> Self {
        let path = inbox.path("pm-escalation.json");
        Self {
            read: path.clone(),
            write: path,
        }
    }
}

/// Why: `inject_block()`; the prompt hook shows unread wake messages on every call (no dedupe).
/// What: as the module doc says; `None` when no wake message is unread, no
/// reply is owed or refused and no missed run is open.
/// Test: the `inject-*` golden cases, `an_outcome_is_owed_until_a_later_reply_also_after_the_ack`.
///
/// # Errors
/// An I/O error from [`escalate`].
pub fn inject_block(
    inbox: &Inbox,
    now: f64,
    sync: &dyn SummarySync,
) -> std::io::Result<Option<String>> {
    inject_block_at(inbox, now, sync, &EscalationState::live(inbox))
}

/// [`inject_block`] with the escalation state at `state` (#12291 W3c-5).
/// Test: `hook_block_shows_an_mcp_hold_row`, `inject_counts_only_hidden_pm_lines_as_more`.
///
/// # Errors
/// An I/O error from [`escalate`].
pub fn inject_block_at(
    inbox: &Inbox,
    now: f64,
    sync: &dyn SummarySync,
    state: &EscalationState,
) -> std::io::Result<Option<String>> {
    let queue = inbox.read_messages();
    // #14516: an acked PM report can still be owed to a Codex thread.
    let owed = owed_lines(inbox, &queue);
    let msgs = queue.map_or_else(|_| Vec::new(), |q| q.messages);
    let wake = inbox.unread_in(msgs, true);
    let esc = escalate(&wake, now, sync, state)?;
    let mut lines = unread_lines(inbox, &wake, &esc);
    lines.extend(owed);
    // #14516: a reply refused at the delivery is a request without an answer.
    lines.extend(refused_lines(inbox, now));
    lines.extend(missed_lines(inbox));
    Ok((!lines.is_empty()).then(|| lines.join("\n")))
}

/// The unread part of [`inject_block_at`]; no lines when no wake message is unread.
/// Test: the `inject-*` golden cases.
fn unread_lines(inbox: &Inbox, wake: &[Message], esc: &PyValue) -> Vec<String> {
    let mut lines = Vec::new();
    if wake.is_empty() {
        return lines;
    }
    let alert = load_dict(&inbox.path("pm-wake-alert.json"));
    if truthy(&alert) {
        let first = get(&alert, "first_ts").map_or_else(|| "None".to_owned(), py_str);
        let attempts = get(&alert, "attempts").map_or_else(|| "0".to_owned(), py_str);
        lines.push(format!("WAKE FAILING since {first} ({attempts} attempts)"));
    }
    let replied = inbox.replied_ids();
    let needs = |m: &Message| m.is_mcp() && !replied.contains(&m.id);
    let shown_mcp: Vec<&Message> = wake.iter().filter(|m| needs(m)).collect();
    let pm: Vec<&Message> = wake.iter().filter(|m| !needs(m)).collect();
    // #13300: every MCP line shows; PM lines fill what is left of MAX_LINES.
    let shown_pm = &pm[..pm.len().min(MAX_LINES.saturating_sub(shown_mcp.len()))];
    if !shown_mcp.is_empty() {
        // #13477: the Rust reply writer, then the no-reply ack (the "no seeded command" line was stale).
        lines.push("MCP MESSAGES UNREAD (outside agent waits on a reply; reply with: trusty-architect-mcp reply <id> \"<text>\"; a plain ack is refused, so ack without a reply with: trusty-architect-inbox ack <id> --outcome ... --no-reply-needed)".to_owned());
        // #13300: `line` starts with the `[MCP]` tag itself.
        lines.extend(shown_mcp.iter().map(|m| line(m)));
    }
    if !shown_pm.is_empty() {
        // #13477: name the Rust binary.
        lines.push(
            "PM MESSAGES UNREAD (ack with trusty-architect-inbox ack <id> --outcome ...)"
                .to_owned(),
        );
        lines.extend(shown_pm.iter().map(|m| line(m)));
    }
    if pm.len() > shown_pm.len() {
        lines.push(format!("+{} more", pm.len() - shown_pm.len()));
    }
    let ids: Vec<String> = get(esc, "push_due")
        .and_then(pairs)
        .unwrap_or(&[])
        .iter()
        .filter(|(_, v)| !get(v, "pushed").is_some_and(truthy))
        .map(|(k, _)| k.clone())
        .collect();
    if !ids.is_empty() {
        // #13477: name the Rust binary.
        lines.push(format!("PUSH DUE (60+ min unacked; PushNotification unless user state Sleeping, then `trusty-architect-inbox push-due --mark`): {}", ids.join(" ")));
    }
    lines
}

/// The summary action's body (`_dashboard_sync`'s `data`); `architect` is the session a message without one is filed under.
pub fn summary_doc(count: usize, oldest: Option<&Message>, now: f64, architect: &str) -> String {
    let at = iso(now);
    let data = match (count, oldest) {
        (n, Some(o)) if n > 0 => {
            // #13300: `render_session(o.get("session") or architect)` and
            // `render_session(o.get("session"))`, as `_dashboard_sync` at pin `3422ecff`.
            let own = o.field("session").filter(|v| truthy(v)).map(py_str);
            let session = render_session(own.as_deref().unwrap_or(architect));
            let shown = render_session(own.as_deref().unwrap_or_default());
            dict(vec![
                ("kind", text("action")),
                ("status", text("open")),
                ("rank", PyValue::Int(PyInt::Small(1))),
                ("urgent", PyValue::Bool(true)),
                ("goal", PyValue::Null),
                ("session", text(&session)),
                ("updated", text(&at)),
                (
                    "title",
                    text(&format!(
                        "[pm] {n} PM messages unacked 30+ min: oldest {} {shown}",
                        o.id
                    )),
                ),
                (
                    "detail",
                    text(&format!(
                        // #13477: name the Rust binary.
                        "{}\nList: trusty-architect-inbox unread --wake-only\nAck: trusty-architect-inbox ack <id> --outcome '<text>'",
                        line(o)
                    )),
                ),
            ])
        }
        _ => dict(vec![
            ("status", text("done")),
            ("done_at", text(&at)),
            ("updated", text(&at)),
            ("outcome", text("all escalated PM messages acked")),
        ]),
    };
    dumps(&data, None, true)
}

/// `_dashboard_sync` over a dashboard-db command line (`prefix` is its argv, e.g. the port binary).
pub struct DbCommandSync<'a> {
    /// The dashboard-db argv prefix.
    pub prefix: Vec<String>,
    /// Free `A` ids now, `None` when unknown (then nothing is created).
    pub free_ids: &'a dyn Fn() -> Option<usize>,
    /// The process runner.
    pub runner: &'a dyn Runner,
    /// The Architect's own session name (#12277).
    pub architect: String,
    /// Where the refusal line goes.
    pub warn: &'a dyn Fn(&str),
}

impl SummarySync for DbCommandSync<'_> {
    fn sync(
        &self,
        item_id: Option<&str>,
        count: usize,
        oldest: Option<&Message>,
        now: f64,
    ) -> Option<String> {
        let body = summary_doc(count, oldest, now, &self.architect);
        let run = |args: &[&str]| {
            let mut argv = self.prefix.clone();
            argv.extend(args.iter().map(|s| (*s).to_owned()));
            self.runner
                .run(&argv, None, std::time::Duration::from_secs(20))
        };
        if let Some(id) = item_id {
            return matches!(
                run(&["update", "items", id, "--json", &body]),
                RunReply::Done { code: 0, .. }
            )
            .then(|| id.to_owned());
        }
        if count == 0 {
            return None;
        }
        if (self.free_ids)().is_none_or(|n| n < MIN_FREE_IDS) {
            (self.warn)(&format!(
                "pm_cursor: fewer than {MIN_FREE_IDS} free A ids; no escalation item created"
            ));
            return None;
        }
        let mut created = loads(&body).ok()?;
        crate::profiles::odict::set(&mut created, "created", text(&iso(now)));
        match run(&[
            "create",
            "items",
            "A",
            "--json",
            &dumps(&created, None, true),
        ]) {
            RunReply::Done {
                code: 0, stdout, ..
            } => loads(&stdout).ok().and_then(|v| get(&v, "id").map(py_str)),
            _ => None,
        }
    }
}
