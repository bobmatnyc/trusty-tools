//! The unread/ack cursor over PM messages: the reading half of `pm_cursor.py` (#12288).
//!
//! Why: a PM message the Architect never acknowledges must keep surfacing;
//! the ack is a cursor beside the queue, so the queue itself is never edited.
//! What: [`Inbox::messages`] reads `pm-messages.jsonl` in order, one entry
//! per distinct line (id `sha1(line)[:12]`); [`Inbox::unread`] lists those
//! with no row in `pm-acks.jsonl` (#13300: the wake-only list keeps every
//! MCP-channel row, whatever its kind). [`Inbox::ack`] and [`Inbox::ack_through`]
//! append ack rows; an MCP-channel message (source `mcp`, session `mcp:*`)
//! with no row in `mcp-replies.jsonl` is refused by `ack` and skipped by
//! `ack_through` unless `no_reply_needed`, which prefixes the outcome
//! `no-reply-needed: `. [`Inbox::record_wake_result`] keeps
//! `pm-wake-alert.json`; [`Inbox::push_due`] lists (and marks) the escalation
//! file's push-due ids. [`fn@line`] is the one-line rendering every list uses;
//! #13300: it starts with the origin tag and renders every row-derived field
//! through `poller::wake_render`.
//! Known gap: the classification reason (`pm_intake.classify`'s second
//! element) is not carried; nothing in this slice prints it.
//! Test: `inbox_cursor_matches_python_goldens` (tests/inbox_parity.rs).

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::classify::alerts::iso;
use crate::poller::digest::pm_message_wakes;
use crate::poller::wake_render;
use crate::profiles::odict::{as_str, dict, get, get_mut, set, setdefault, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::{collapse_space, splitlines};
use crate::pyval::{dumps, py_str, truthy};
use crate::sha1::sha1_hex;

/// `TEXT_CHARS`.
pub const TEXT_CHARS: usize = 120;
/// The outcome prefix of an ack that needed no reply.
pub const NO_REPLY_PREFIX: &str = "no-reply-needed: ";

/// One queued PM message.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// `sha1(line)[:12]`.
    pub id: String,
    pub(crate) msg: PyValue,
}

impl Message {
    /// `classify(msg)[0]`: `wake` or `hold`.
    pub fn cls(&self) -> &'static str {
        match super::to_json(&self.msg) {
            serde_json::Value::Object(m) if pm_message_wakes(&m) => "wake",
            serde_json::Value::Object(_) => "hold",
            _ => "wake",
        }
    }

    /// `is_mcp(msg)`: queued by the MCP channel, an outside agent waits on a reply.
    pub fn is_mcp(&self) -> bool {
        as_str(get(&self.msg, "source")) == Some("mcp")
            || get(&self.msg, "session")
                .filter(|s| truthy(s))
                .is_some_and(|s| is_mcp_session(&py_str(s)))
    }

    pub(crate) fn field(&self, k: &str) -> Option<&PyValue> {
        get(&self.msg, k)
    }
}

/// The session arm of [`Message::is_mcp`]: an `mcp:*` session is the MCP
/// channel's. Shared with the parity ack-race rule (#13234), which has the
/// row's session but not the message.
pub fn is_mcp_session(session: &str) -> bool {
    session.starts_with("mcp:")
}

/// `ValueError` / `ReplyRequired` text of a refused ack.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct AckError(pub String);

/// Python text-mode lines: `\r\n` and `\r` read as `\n`.
pub(crate) fn text_lines(bytes: &[u8]) -> Vec<String> {
    let t = String::from_utf8_lossy(bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    t.split('\n').map(str::to_owned).collect()
}

fn ids_in(path: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    text_lines(&bytes)
        .iter()
        .filter_map(|l| loads(l).ok())
        .filter_map(|v| as_str(get(&v, "id")).map(str::to_owned))
        .collect()
}

/// Why: every unread, escalation and hook list shows a message through this
/// one line, and `pm-messages.jsonl` is a file any local writer can append
/// to; a forged row must not show owner-marker-like text there (#13300).
/// What: `pm_cursor._line(m)` at Architect pin `3422ecff`: the origin tag
/// (`[pm]`, `[MCP]`, or the fixed owner-panel tag), the id, the ts in the UTC
/// stamp shape (else `?`), the session through `render` (else `?`), the kind
/// (else `kind?`), `PR#n` and `head[:10]` through `render`; then a panel
/// row's `task=` id (32 characters at most) and nothing else, or for any other
/// row the rendered text, whitespace runs collapsed, 120 characters at most.
/// Test: `cursor_line_matches_the_pinned_render` (tests/inbox_render_13300.rs).
pub fn line(m: &Message) -> String {
    // #13300: Python `str(m.get(k) or "?")`.
    let or_q = |k: &str| {
        m.field(k)
            .filter(|v| truthy(v))
            .map_or_else(|| "?".to_owned(), py_str)
    };
    let panel = as_str(m.field("source")) == Some(wake_render::SOURCE);
    let tag = if panel {
        wake_render::PANEL_TAG
    } else if m.is_mcp() {
        "[MCP]"
    } else {
        "[pm]"
    };
    let kind = m.field("kind").map(super::to_json);
    let mut bits = vec![
        tag.to_owned(),
        m.id.clone(),
        wake_render::render_ts(as_str(m.field("ts"))),
        wake_render::render(&or_q("session")),
        wake_render::render_kind(kind.as_ref()),
    ];
    if let Some(pr) = m.field("pr").filter(|v| truthy(v)) {
        bits.push(wake_render::render(&format!("PR#{}", py_str(pr))));
    }
    if let Some(h) = m.field("head").filter(|v| truthy(v)) {
        // #13300: render first, then cut, as `render(str(head))[:10]`.
        bits.push(wake_render::take(&wake_render::render(&py_str(h)), 10));
    }
    if panel {
        // #13300: a panel row shows its task id, never its own text.
        let task = wake_render::take(&wake_render::render(&or_q("task_id")), 32);
        bits.push(format!("task={task}"));
        return bits.join(" ");
    }
    let raw = m
        .field("text")
        .filter(|v| truthy(v))
        .map_or_else(String::new, py_str);
    // `re.sub(r"\s+", " ", render(t)).strip()` is the whitespace runs collapsed.
    let text = wake_render::take(&collapse_space(&wake_render::render(&raw)), TEXT_CHARS);
    format!("{} {text}", bits.join(" "))
}

/// `pm-messages.jsonl` as read.
pub(crate) struct Queue {
    /// The messages, in order.
    pub messages: Vec<Message>,
    /// The lines that are not blank and hold no JSON object.
    pub unreadable: Vec<String>,
}

/// The inbox directory and its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inbox {
    /// `inbox/`.
    pub dir: PathBuf,
}

impl Inbox {
    /// `ARCHITECT_INBOX_DIR`, else `SUPERVISOR_INBOX_DIR`, else `<checkout>/inbox` (empty counts as unset).
    pub fn locate(env: &dyn Fn(&str) -> Option<String>, checkout: Option<&Path>) -> Option<Self> {
        let set = |k: &str| env(k).filter(|v| !v.is_empty());
        let dir = set("ARCHITECT_INBOX_DIR")
            .or_else(|| set("SUPERVISOR_INBOX_DIR"))
            .map(PathBuf::from)
            .or_else(|| checkout.map(|c| c.join("inbox")))?;
        Some(Self { dir })
    }

    /// A file in the inbox.
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// `JsonlSource.messages()`: the first of two equal lines wins.
    /// Test: `messages_time_grows_linearly_with_distinct_rows`,
    /// `messages_and_unread_keep_order_and_the_first_of_equal_rows`.
    pub fn messages(&self) -> Vec<Message> {
        self.read_messages()
            .map_or_else(|_| Vec::new(), |q| q.messages)
    }

    /// [`Inbox::messages`] with the failures it hides: a file that cannot be
    /// read is an error, and the lines it skips are returned (#14516).
    /// Test: `an_unreadable_record_is_reported_and_not_read_as_nothing_owed`.
    pub(crate) fn read_messages(&self) -> std::io::Result<Queue> {
        let bytes = std::fs::read(self.path("pm-messages.jsonl"))?;
        let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
        let mut out: Vec<Message> = Vec::new();
        let mut unreadable = Vec::new();
        // #14597: a set, not a search of `out`; the hook reads the whole queue on every call.
        let mut seen: HashSet<String> = HashSet::new();
        for l in splitlines(&text) {
            let Ok(msg @ PyValue::Dict(_)) = loads(l) else {
                if !l.trim().is_empty() {
                    unreadable.push(l.to_owned());
                }
                continue;
            };
            let id: String = sha1_hex(l.as_bytes()).chars().take(12).collect();
            if seen.insert(id.clone()) {
                out.push(Message { id, msg });
            }
        }
        Ok(Queue {
            messages: out,
            unreadable,
        })
    }

    /// `acked_ids()`.
    pub fn acked_ids(&self) -> Vec<String> {
        ids_in(&self.path("pm-acks.jsonl"))
    }

    /// `replied_ids()`.
    pub fn replied_ids(&self) -> Vec<String> {
        ids_in(&self.path("mcp-replies.jsonl"))
    }

    /// `unread(wake_only)`: unacked messages in order; `wake_only` keeps `wake` rows and every MCP row.
    /// Test: `unread_wake_only_keeps_an_mcp_hold_row` (tests/inbox_mcp_hold_13300.rs),
    /// `unread_time_grows_linearly_with_messages_and_acks`.
    pub fn unread(&self, wake_only: bool) -> Vec<Message> {
        self.unread_in(self.messages(), wake_only)
    }

    /// [`Inbox::unread`] over messages already read.
    // #14516: the hook reads the queue once for both of its lists.
    pub(crate) fn unread_in(&self, msgs: Vec<Message>, wake_only: bool) -> Vec<Message> {
        // #14597: a set, not a search of the ack list per message.
        let done: HashSet<String> = self.acked_ids().into_iter().collect();
        msgs.into_iter()
            // #13300: an outside agent waits on an MCP reply whatever the kind (pin R9).
            .filter(|m| !done.contains(&m.id) && (!wake_only || m.cls() == "wake" || m.is_mcp()))
            .collect()
    }

    fn write_acks(&self, ids: &[String], outcome: &str, now: f64) -> std::io::Result<()> {
        let path = self.path("pm-acks.jsonl");
        std::fs::create_dir_all(&self.dir)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        for i in ids {
            let row = dict(vec![
                ("ts", text(&iso(now))),
                ("id", text(i)),
                ("outcome", text(outcome)),
            ]);
            f.write_all(format!("{}\n", dumps(&row, None, false)).as_bytes())?;
        }
        Ok(())
    }

    fn split_stranded(&self, todo: &[String], msgs: &[Message]) -> Vec<String> {
        // #14597: sets, not a search of the messages and the replies per id.
        let mcp: HashSet<&String> = msgs.iter().filter(|m| m.is_mcp()).map(|m| &m.id).collect();
        let replied: HashSet<String> = self.replied_ids().into_iter().collect();
        todo.iter()
            .filter(|i| mcp.contains(i) && !replied.contains(*i))
            .cloned()
            .collect()
    }

    /// Why: `ack(ids, outcome)`; the Architect clears what it handled.
    /// What: as the module doc says; returns the ids acked now (already-acked ones are skipped).
    /// Test: the `ack-*` golden cases.
    ///
    /// # Errors
    /// [`AckError`] for an unknown id or an unreplied MCP message; an I/O error while appending.
    pub fn ack(
        &self,
        ids: &[String],
        outcome: &str,
        now: f64,
        no_reply_needed: bool,
    ) -> Result<Result<Vec<String>, AckError>, std::io::Error> {
        let msgs = self.messages();
        let bad: Vec<&str> = ids
            .iter()
            .filter(|i| !msgs.iter().any(|m| &m.id == *i))
            .map(String::as_str)
            .collect();
        if !bad.is_empty() {
            return Ok(Err(AckError(format!(
                "unknown message id: {}",
                bad.join(" ")
            ))));
        }
        let done = self.acked_ids();
        let mut todo: Vec<String> = Vec::new();
        for i in ids {
            if !done.contains(i) && !todo.contains(i) {
                todo.push(i.clone());
            }
        }
        let stranded = self.split_stranded(&todo, &msgs);
        if !stranded.is_empty() && !no_reply_needed {
            // #13477: name the Rust reply writer, then the Rust no-reply ack.
            let replies: Vec<String> = stranded
                .iter()
                .map(|i| format!("trusty-architect-mcp reply {i} \"<text>\""))
                .collect();
            let cmds: Vec<String> = stranded
                .iter()
                .map(|i| {
                    format!("trusty-architect-inbox ack {i} --outcome \"<text>\" --no-reply-needed")
                })
                .collect();
            return Ok(Err(AckError(format!(
                "MCP message has no reply; the sender would stay pending. Reply (writes the reply and the ack): {}; to ack without one: {}",
                replies.join("; "),
                cmds.join("; ")
            ))));
        }
        let plain: Vec<String> = todo
            .iter()
            .filter(|i| !stranded.contains(i))
            .cloned()
            .collect();
        self.write_acks(&plain, outcome, now)?;
        self.write_acks(&stranded, &format!("{NO_REPLY_PREFIX}{outcome}"), now)?;
        Ok(Ok(todo))
    }

    /// Why: `ack_through(mid, outcome)`; a sweep up to one message never strands an outside agent.
    /// What: acks every unacked message up to `mid`; unreplied MCP ones go to `skipped` unless `no_reply_needed`.
    /// Test: the `ack-through-*` golden cases,
    /// `ack_through_time_grows_linearly_with_few_open`,
    /// `ack_through_time_grows_linearly_with_most_open`,
    /// `ack_through_keeps_ids_skips_errors_and_written_rows`.
    ///
    /// # Errors
    /// [`AckError`] for an unknown id; an I/O error while appending.
    pub fn ack_through(
        &self,
        mid: &str,
        outcome: &str,
        now: f64,
        no_reply_needed: bool,
        skipped: &mut Vec<String>,
    ) -> Result<Result<Vec<String>, AckError>, std::io::Error> {
        let msgs = self.messages();
        let Some(end) = msgs.iter().position(|m| m.id == mid) else {
            return Ok(Err(AckError(format!("unknown message id: {mid}"))));
        };
        // #14597: a set, not a search of the ack list per message.
        let done: HashSet<String> = self.acked_ids().into_iter().collect();
        let mut todo: Vec<String> = msgs[..=end]
            .iter()
            .map(|m| m.id.clone())
            .filter(|i| !done.contains(i))
            .collect();
        let mut stranded = self.split_stranded(&todo, &msgs);
        if !stranded.is_empty() && !no_reply_needed {
            skipped.extend(stranded.iter().cloned());
            todo.retain(|i| !stranded.contains(i));
            stranded.clear();
        }
        let plain: Vec<String> = todo
            .iter()
            .filter(|i| !stranded.contains(i))
            .cloned()
            .collect();
        self.write_acks(&plain, outcome, now)?;
        self.write_acks(&stranded, &format!("{NO_REPLY_PREFIX}{outcome}"), now)?;
        Ok(Ok(todo))
    }

    /// `record_wake_result(result)`: a `failed...` phrase counts an attempt, `sent...` clears the alert.
    ///
    /// # Errors
    /// An I/O error while saving the alert file.
    pub fn record_wake_result(&self, result: &str, now: f64) -> std::io::Result<()> {
        let path = self.path("pm-wake-alert.json");
        if result.starts_with("failed") {
            let mut st = load_dict(&path);
            setdefault(&mut st, "first_ts", text(&iso(now)));
            let attempts = get(&st, "attempts")
                .map_or(Some(0), py_int)
                .ok_or_else(|| std::io::Error::other("ValueError: invalid literal for int()"))?;
            set(
                &mut st,
                "attempts",
                PyValue::Int(PyInt::Small(attempts + 1)),
            );
            set(&mut st, "last_ts", text(&iso(now)));
            save(&path, &st)?;
        } else if result.starts_with("sent") {
            let _ = std::fs::remove_file(path);
        }
        Ok(())
    }

    /// `push_due(mark)`: escalated ids not yet pushed; `mark` records them as pushed now.
    ///
    /// # Errors
    /// An I/O error while saving the marks.
    pub fn push_due(&self, mark: bool, now: f64) -> std::io::Result<Vec<String>> {
        let path = self.path("pm-escalation.json");
        let mut st = load_dict(&path);
        let pending = |st: &PyValue| -> Vec<String> {
            get(st, "push_due")
                .and_then(crate::profiles::odict::pairs)
                .unwrap_or(&[])
                .iter()
                .filter(|(_, v)| !get(v, "pushed").is_some_and(truthy))
                .map(|(k, _)| k.clone())
                .collect()
        };
        let ids = pending(&st);
        if mark && !ids.is_empty() {
            if let Some(due) = get_mut(&mut st, "push_due") {
                for k in &ids {
                    if let Some(row) = get_mut(due, k) {
                        set(row, "pushed", text(&iso(now)));
                    }
                }
            }
            save(&path, &st)?;
        }
        Ok(ids)
    }
}

/// `int(v)` for the JSON values a state file holds.
pub(crate) fn py_int(v: &PyValue) -> Option<i64> {
    match v {
        PyValue::Int(PyInt::Small(i)) => Some(*i),
        PyValue::Bool(b) => Some(i64::from(*b)),
        PyValue::Float(f) if f.is_finite() => Some(f.trunc() as i64),
        PyValue::Str(s) => crate::poller::pyfmt::py_int(s),
        _ => None,
    }
}

/// `_load(path)`: the JSON object, `{}` on any error or a non-object.
pub(crate) fn load_dict(path: &Path) -> PyValue {
    std::fs::read(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|t| loads(&t).ok())
        .filter(|v| matches!(v, PyValue::Dict(_)))
        .unwrap_or(PyValue::Dict(Vec::new()))
}

/// `_save(path, data)`: `json.dump` to `<path>.tmp`, then replace.
pub(crate) fn save(path: &Path, data: &PyValue) -> std::io::Result<()> {
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    std::fs::write(&tmp, dumps(data, None, true))?;
    std::fs::rename(tmp, path)
}
