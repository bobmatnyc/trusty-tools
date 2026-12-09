//! `chat_turns.py`: a target session's whole conversation, read from its
//! transcript records, each user turn labelled by where it came from.
//!
//! Why: the dashboard chat's Main thread shows every turn of the target
//! session (dashboard posts, relays, the app, the terminal, system turns),
//! and an item thread the turns that name its id.
//! What: [`classify`] labels one user turn; [`Conversation::ingest`] is
//! `ConvTail._ingest` without the byte tail (the seam: the out-of-slice
//! `chat_activity.Tail` reads the transcript and hands each record and its
//! offset in); [`page`], [`mentions`], [`clear_name`], [`calls`].
//! Every kept text passes the [`Redact`] seam before it is stored.
//! Known gap: the prototype labels a mid-turn owner message with a fixed
//! owner name; the caller passes it as `owner` here.
//! Test: `chat_turns_match_python`.

use serde_json::{Value, json};

use super::footer::strip_footer;
use super::rx::{chars, dash_id, find, find_all, free_after, free_before, il_id, st};
use super::thread::{cross_tags, parse_block, parse_suggestions, strip_blocks, strip_reminders};
pub use super::turn_kind::classify;
use super::turn_kind::dash_mark;
use super::{Redact, clen, get_str, head, py_str, truthy};
use crate::pystr::{collapse_space, is_digit, strip};

/// Characters of a user or assistant text kept per turn.
pub const TEXT_MAX: usize = 8000;
/// Characters of a system turn's head.
pub const HEAD_MAX: usize = 160;
/// Turns kept per transcript.
pub const MAX_TURNS: usize = 3000;
/// Turns per page, and turns returned for a `from` request.
pub const PAGE: usize = 100;
pub const PAGE_MAX: usize = 1000;
/// Characters of a turn's text blocks kept for search.
pub const SAID_MAX: usize = 20000;
/// Tool calls listed per activity row (`chat_activity.SPAN_MAX`).
pub const SPAN_MAX: usize = 50;
/// The label of a `/clear` turn.
pub const CLEAR_LABEL: &str = "command /clear";

/// One user turn and its final reply.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub off: i64,
    pub uuid: String,
    pub ts: String,
    /// The block a `[... chat <thread> HH:MMZ re b....]` marker names.
    pub re: Option<String>,
    pub source: String,
    pub label: String,
    pub thread: Option<String>,
    pub text: String,
    pub images: usize,
    pub reply: String,
    pub reply_ts: String,
    pub said: String,
    pub il: Option<Vec<(String, String)>>,
    pub suggest: Vec<String>,
    pub mid: bool,
    parts: Vec<String>,
}

fn cut(s: &str, n: usize) -> String {
    let len = clen(s);
    if len <= n {
        s.to_owned()
    } else {
        format!("{} … [{} more characters not shown]", head(s, n), len - n)
    }
}

/// `TAG.sub(" ", s)`: every `<[^>\n]{1,200}>` replaced by a space.
fn cut_tags(s: &str) -> String {
    let c = chars(s);
    let (mut out, mut i) = (String::new(), 0);
    while i < c.len() {
        if c[i] == '<' {
            let n = c[i + 1..]
                .iter()
                .take_while(|x| **x != '>' && **x != '\n')
                .count();
            if (1..=200).contains(&n) && c.get(i + 1 + n) == Some(&'>') {
                out.push(' ');
                i += n + 2;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// A system turn's short head: the notification summary (or the message
/// body), tags dropped, whitespace folded, redacted, cut.
fn system_head(body: &str, redact: Redact<'_>) -> String {
    let c = chars(body);
    let summary =
        find(&c, 0, "<summary>").and_then(|s| Some((s + 9, find(&c, s + 9, "</summary>")?)));
    let src = match summary {
        Some((a, b)) => st(&c[a..b]),
        None => cross_tags(body)
            .into_iter()
            .next()
            .map_or_else(|| body.to_owned(), |(_, b)| b),
    };
    let s = redact(&collapse_space(&cut_tags(&src)));
    if clen(&s) <= HEAD_MAX {
        s
    } else {
        format!("{}…", head(&s, HEAD_MAX - 1))
    }
}

/// `(text, image count)` of a message content.
fn parts_of(content: Option<&Value>) -> (String, usize) {
    match content {
        Some(Value::String(s)) => (s.clone(), 0),
        Some(Value::Array(a)) => {
            let texts: Vec<&str> = a
                .iter()
                .filter(|b| get_str(b, "type") == Some("text"))
                .map(|b| get_str(b, "text").unwrap_or(""))
                .collect();
            (
                texts.join("\n"),
                a.iter()
                    .filter(|b| get_str(b, "type") == Some("image"))
                    .count(),
            )
        }
        _ => (String::new(), 0),
    }
}

/// The conversation half of `ConvTail`: turns, the transcript offset reads
/// began at (`start`), the last `turn_duration` (`ended`) and the last
/// compaction boundary (`boundary`, -1 for none).
#[derive(Debug, Clone)]
pub struct Conversation {
    pub turns: Vec<Turn>,
    pub start: i64,
    pub ended: i64,
    pub boundary: i64,
    /// The label of an owner message absorbed mid-turn.
    pub owner: String,
}

impl Conversation {
    /// An empty conversation; `owner` labels a mid-turn owner message.
    pub fn new(owner: &str) -> Self {
        Self {
            turns: Vec::new(),
            start: 0,
            ended: -1,
            boundary: -1,
            owner: owner.to_owned(),
        }
    }

    /// One transcript record at byte offset `off`.
    pub fn ingest(&mut self, rec: &Value, off: i64, redact: Redact<'_>) {
        if truthy(rec.get("isSidechain")) {
            return;
        }
        let t = get_str(rec, "type");
        let content = rec.get("message").and_then(|m| m.get("content"));
        match t {
            Some("user") if !truthy(rec.get("isMeta")) => {
                let tool = content
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(|b| get_str(b, "type") == Some("tool_result")));
                if tool {
                    return;
                }
                self.turn(rec, content, off, rec, false, redact);
            }
            Some("attachment") => {
                if let Some(a) = rec
                    .get("attachment")
                    .filter(|a| get_str(a, "type") == Some("queued_command"))
                {
                    self.turn(rec, a.get("prompt"), off, a, true, redact);
                }
            }
            Some("assistant") if !self.turns.is_empty() => self.reply(rec, content, redact),
            Some("system") if get_str(rec, "subtype") == Some("turn_duration") => self.ended = off,
            _ => {}
        }
        let compact = (t == Some("system") && get_str(rec, "subtype") == Some("compact_boundary"))
            || truthy(rec.get("isCompactSummary"));
        if compact {
            self.boundary = off;
        }
    }

    fn reply(&mut self, rec: &Value, content: Option<&Value>, redact: Redact<'_>) {
        let Some(blocks) = content.and_then(Value::as_array) else {
            return;
        };
        for b in blocks {
            let raw = get_str(b, "text").unwrap_or("");
            if get_str(b, "type") != Some("text") || strip(raw).is_empty() {
                continue;
            }
            let Some(last) = self.turns.last_mut() else {
                return;
            };
            let blk = parse_block(raw);
            let said = format!("{}\n{}", last.said, redact(raw));
            let n = clen(&said);
            last.said = said.chars().skip(n.saturating_sub(SAID_MAX)).collect();
            let prose = strip(&strip_footer(&redact(&strip_blocks(raw)))).to_owned();
            if !prose.is_empty() && !last.parts.contains(&prose) {
                last.parts.push(prose);
            }
            last.reply = cut(&last.parts.join("\n\n"), TEXT_MAX);
            last.reply_ts = if truthy(rec.get("timestamp")) {
                rec.get("timestamp").map(py_str).unwrap_or_default()
            } else {
                String::new()
            };
            last.suggest = parse_suggestions(raw, blk.as_deref())
                .iter()
                .map(|x| redact(x))
                .collect();
            last.il = blk.map(|b| b.into_iter().map(|(k, v)| (k, redact(&v))).collect());
        }
    }

    fn turn(
        &mut self,
        rec: &Value,
        content: Option<&Value>,
        off: i64,
        meta: &Value,
        mid: bool,
        redact: Redact<'_>,
    ) {
        let (text, images) = parts_of(content);
        let (source, label, thread) = classify(&text, meta, mid, &self.owner);
        let stripped = strip_reminders(&text);
        let body = strip(&stripped);
        let keep = if source == "system" {
            system_head(body, redact)
        } else {
            cut(&redact(body), TEXT_MAX)
        };
        let re = if source == "dashboard" {
            dash_mark(&chars(body)).and_then(|(_, re)| re)
        } else {
            None
        };
        let s = |k: &str| {
            if truthy(rec.get(k)) {
                rec.get(k).map(py_str)
            } else {
                None
            }
        };
        self.turns.push(Turn {
            off,
            uuid: s("uuid").unwrap_or_else(|| format!("o{off}")),
            ts: s("timestamp").unwrap_or_default(),
            re,
            source,
            label,
            thread,
            text: keep,
            images,
            reply: String::new(),
            reply_ts: String::new(),
            said: String::new(),
            il: None,
            suggest: Vec::new(),
            mid,
            parts: Vec::new(),
        });
        if self.turns.len() > 2 * MAX_TURNS {
            self.turns.drain(..self.turns.len() - MAX_TURNS);
        }
    }

    /// True for the last turn while the session's turn has not ended.
    pub fn is_open(&self, turn: &Turn) -> bool {
        self.turns.last().is_some_and(|l| std::ptr::eq(l, turn)) && self.ended < turn.off
    }
}

/// `Cleared HH:MMZ` (with the date when it is not `today`), or `Cleared`.
pub fn clear_name(ts: &str, today: &str) -> String {
    let c = chars(ts);
    let d = |r: std::ops::Range<usize>| {
        r.into_iter()
            .all(|k| c.get(k).is_some_and(|x| is_digit(*x)))
    };
    let ok = d(0..4)
        && c.get(4) == Some(&'-')
        && d(5..7)
        && c.get(7) == Some(&'-')
        && d(8..10)
        && c.get(10) == Some(&'T')
        && d(11..13)
        && c.get(13) == Some(&':')
        && d(14..16);
    if !ok {
        return "Cleared".to_owned();
    }
    let date = st(&c[..10]);
    let day = if date == today {
        String::new()
    } else {
        format!("{date} ")
    };
    format!("Cleared {day}{}:{}Z", st(&c[11..13]), st(&c[14..16]))
}

/// The ids a turn names: IL ids, dashboard ids, and its own thread.
pub fn turn_ids(turn: &Turn) -> Vec<String> {
    let c = chars(&format!("{}\n{}", turn.text, turn.reply));
    let mut ids: Vec<String> = find_all(&c, |c, i| il_id(c, i, "ir", false))
        .into_iter()
        .chain(find_all(&c, dash_id))
        .map(|(a, b)| st(&c[a..b]))
        .collect();
    ids.extend(turn.thread.clone());
    ids.sort();
    ids.dedup();
    ids
}

/// True when the turn's text or reply names `tid` (an id, or any other
/// string as a whole `[\w-]`-bounded word).
pub fn mentions(turn: &Turn, tid: &str) -> bool {
    if turn_ids(turn).iter().any(|i| i == tid) {
        return true;
    }
    let t = chars(tid);
    if il_id(&t, 0, "ir", false) == Some(t.len()) || dash_id(&t, 0) == Some(t.len()) {
        return false;
    }
    let hay = chars(&format!("{}\n{}", turn.text, turn.reply));
    (0..=hay.len().saturating_sub(t.len())).any(|i| {
        hay[i..].starts_with(&t) && free_before(&hay, i, "-") && free_after(&hay, i + t.len(), "-")
    })
}

/// `(window, more)`: indices of the turns passing `pred`, newest last. `frm`:
/// every turn at or after that offset (up to [`PAGE_MAX`]); `before`: the
/// `limit` turns before it; neither: the latest `limit`. `more` is true when
/// a passing turn precedes the window.
pub fn page(
    turns: &[Turn],
    pred: impl Fn(&Turn) -> bool,
    before: Option<i64>,
    frm: Option<i64>,
    limit: usize,
) -> (Vec<usize>, bool) {
    let sel: Vec<usize> = (0..turns.len()).filter(|&i| pred(&turns[i])).collect();
    let tail = |v: Vec<usize>, n: usize| v[v.len().saturating_sub(n)..].to_vec();
    let win = match (frm, before) {
        (Some(f), _) => tail(
            sel.iter().copied().filter(|&i| turns[i].off >= f).collect(),
            PAGE_MAX,
        ),
        (None, Some(b)) => tail(
            sel.iter().copied().filter(|&i| turns[i].off < b).collect(),
            limit,
        ),
        (None, None) => tail(sel.clone(), limit),
    };
    let more = !sel.is_empty()
        && win
            .first()
            .is_none_or(|&w| turns[sel[0]].off < turns[w].off);
    (win, more)
}

/// One activity event of the transcript tail (`chat_activity`'s compact
/// event): offset, time, kind (`tool` for a tool call), tool name, short
/// target and call id.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolEvent {
    pub off: i64,
    pub ts: Value,
    pub k: String,
    pub name: Value,
    pub target: Value,
    pub id: String,
}

/// `{calls, total}`: the tool calls with `lo <= off < hi` (`hi` `None`: to
/// the end), the last `limit` of them; `running` when the call is pending.
pub fn calls(
    events: &[ToolEvent],
    pending: &[String],
    lo: i64,
    hi: Option<i64>,
    limit: usize,
) -> Value {
    let a = events.partition_point(|e| e.off < lo);
    let b = hi.map_or(events.len(), |h| events.partition_point(|e| e.off < h));
    let got: Vec<Value> = events[a..b.max(a)]
        .iter()
        .filter(|e| e.k == "tool")
        .map(|e| json!({"ts": e.ts, "name": e.name, "target": e.target, "running": pending.contains(&e.id)}))
        .collect();
    let total = got.len();
    let kept = Value::Array(got[total.saturating_sub(limit)..].to_vec());
    json!({"calls": kept, "total": total})
}
