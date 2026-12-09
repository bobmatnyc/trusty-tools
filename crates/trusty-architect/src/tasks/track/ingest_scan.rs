//! The transcript side of `task_ingest.py`: what one transcript's new bytes
//! say, before anything is stored.
//!
//! Why: the ingest stores each LLM response once, with the task the
//! transcript named; the byte scan must find the same messages, counts and
//! task tags as the script, or the Tasks view's totals move.
//! What: [`scan_bytes`] (complete lines to rows, the sticky `Task:` line
//! carried in [`Sticky`]), [`last_return`] (what a subagent's final message
//! handed back), [`bound_stamp`], [`tool_use_id`] and [`agent_head`] (the
//! dispatch prompt and `.meta.json` of a subagent transcript), over the
//! `dashboard_tasks.py` helpers [`ts_of`] and [`text_of`] and the script's
//! regexes, matched by hand (`TASK_B`, `TASK_LINE`, `BOUND`, `PULSE`).
//! Test: `scan_bytes_matches_python`, `last_return_matches_python`,
//! `agent_files_match_python` (tests/tasks_track_ingest.rs).
// #12292: W3d1, the task_ingest writer side.

use std::path::Path;

use serde_json::Value;

use super::resolve::MALFORMED;
use crate::pystr::{is_digit, is_space, is_word, strip};

/// `dashboard_tasks.STICKY_S`: a `Task:` line holds for this long.
pub const STICKY_S: f64 = 12.0 * 3600.0;
/// `UNKNOWN_MODEL`.
pub const UNKNOWN_MODEL: &str = "unknown";

/// The sticky `Task:` line a file carries between scans.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sticky {
    /// The task id.
    pub task: Option<String>,
    /// When it was seen.
    pub ts: Option<f64>,
}

/// One scanned message: `[mid, ts, out, raw, origin, in, cache_read, cache_write, model]`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScanRow {
    /// The message id.
    pub mid: String,
    /// Epoch seconds.
    pub ts: f64,
    /// `output_tokens`.
    pub out: i64,
    /// The task the transcript named.
    pub raw: Option<String>,
    /// `line`, `sticky`, `prompt` or `""`.
    pub origin: &'static str,
    /// `input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`.
    pub usage: [i64; 3],
    /// `message.model`, else [`UNKNOWN_MODEL`].
    pub model: String,
}

/// `dashboard_tasks._ts(b)`: `YYYY-MM-DDTHH:MM:SS[.mmm]` as UTC epoch
/// seconds; the fields are not range-checked past what `timegm` refuses.
pub fn ts_of(b: &[u8]) -> Option<f64> {
    let int = |lo: usize, hi: usize| -> Option<i64> {
        let s = std::str::from_utf8(b.get(lo..hi.min(b.len()))?).ok()?;
        let s = s.trim_matches(|c: char| c.is_ascii_whitespace());
        let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
        if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    };
    let (y, mo, d) = (int(0, 4)?, int(5, 7)?, int(8, 10)?);
    let (h, mi, s) = (int(11, 13)?, int(14, 16)?, int(17, 19)?);
    if !(1..=9999).contains(&y) || !(1..=12).contains(&mo) {
        return None;
    }
    let first = chrono::NaiveDate::from_ymd_opt(y as i32, mo as u32, 1)?;
    let days = first.signed_duration_since(chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?);
    let t = ((days.num_days() + d - 1) * 24 + h) * 3600 + mi * 60 + s;
    let frac = if b.len() >= 23 && b.get(19) == Some(&b'.') {
        int(20, 23)? as f64 / 1000.0
    } else {
        0.0
    };
    Some(t as f64 + frac)
}

/// `dashboard_tasks._text(content)`: a string, or the text blocks joined.
pub fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .map(|b| b.get("text").and_then(Value::as_str).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The ends of `(?:[a-z]{2}-)?T[0-9a-km-np-z]{2,3}` at `i`, longest first.
fn id_ends(s: &[char], i: usize) -> Vec<usize> {
    let lower = |k: usize| s.get(k).is_some_and(char::is_ascii_lowercase);
    let t = if lower(i) && lower(i + 1) && s.get(i + 2) == Some(&'-') {
        i + 3
    } else {
        i
    };
    if s.get(t) != Some(&'T') {
        return Vec::new();
    }
    let cls = |k: usize| {
        s.get(k).is_some_and(|c| {
            c.is_ascii_digit() || (c.is_ascii_lowercase() && *c != 'l' && *c != 'o')
        })
    };
    let run = (1..=3).take_while(|n| cls(t + n)).count();
    (2..=run.min(3)).rev().map(|n| t + 1 + n).collect()
}

/// `\b` after position `e` (the character before it is a word character).
fn boundary(s: &[char], e: usize, ascii: bool) -> bool {
    s.get(e).is_none_or(|c| {
        !if ascii {
            c.is_ascii_alphanumeric() || *c == '_'
        } else {
            is_word(*c)
        }
    })
}

/// `Task:\s*` at `i`: the index after the whitespace.
fn after_task(s: &[char], i: usize, ascii: bool) -> Option<usize> {
    if s.get(i..i + 5)? != ['T', 'a', 's', 'k', ':'] {
        return None;
    }
    let ws = |c: &char| {
        if ascii {
            matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}')
        } else {
            is_space(*c)
        }
    };
    Some(i + 5 + s[i + 5..].iter().take_while(|c| ws(c)).count())
}

/// `Task:\s*(<id>)\b` at `i`: the id's span.
fn tag_at(s: &[char], i: usize, ascii: bool) -> Option<(usize, usize)> {
    let j = after_task(s, i, ascii)?;
    id_ends(s, j)
        .into_iter()
        .find(|e| boundary(s, *e, ascii))
        .map(|e| (j, e))
}

/// `TASK_B.search(line)`: the first `Task: <id>` tag of a byte line.
pub fn task_b(line: &[u8]) -> Option<String> {
    let s: Vec<char> = line.iter().map(|b| char::from(*b)).collect();
    (0..s.len())
        .find_map(|i| tag_at(&s, i, true))
        .map(|(a, b)| s[a..b].iter().collect())
}

/// Line starts of `s` (`re.M`'s `^`).
fn line_starts(s: &[char]) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain((0..s.len()).filter(|i| s[*i] == '\n').map(|i| i + 1))
}

/// `TASK_LINE.search(text)`: `(id, end of match)`.
fn task_line(s: &[char]) -> Option<(String, usize)> {
    line_starts(s)
        .find_map(|i| tag_at(s, i, false))
        .map(|(a, b)| (s[a..b].iter().collect(), b))
}

/// `BOUND.search(text)`: the `@MMDD` stamp of the first `^Task: <id>`, if any.
fn bound(s: &[char]) -> Option<Option<String>> {
    line_starts(s).find_map(|i| {
        let j = after_task(s, i, false)?;
        for e in id_ends(s, j) {
            if s.get(e) == Some(&'@') {
                let n = s[e + 1..].iter().take_while(|c| is_digit(**c)).count();
                if n > 0 && boundary(s, e + 1 + n, false) {
                    return Some(Some(s[e..e + 1 + n].iter().collect()));
                }
            }
            if boundary(s, e, false) {
                return Some(None);
            }
        }
        None
    })
}

/// `PULSE.match(last)`: the full `<id>@MMDD` tag of a `Task: <id>@MMDD |
/// done: <x>` line.
fn pulse(s: &[char]) -> Option<String> {
    let j = after_task(s, 0, false)?;
    id_ends(s, j).into_iter().find_map(|e| {
        if s.get(e) != Some(&'@') {
            return None;
        }
        let n = s[e + 1..].iter().take_while(|c| is_digit(**c)).count();
        let mut k = e + 1 + n;
        let skip = |k: &mut usize| *k += s[*k..].iter().take_while(|c| is_space(**c)).count();
        skip(&mut k);
        if n == 0 || s.get(k) != Some(&'|') {
            return None;
        }
        k += 1;
        skip(&mut k);
        if s.get(k..k + 5)? != ['d', 'o', 'n', 'e', ':'] {
            return None;
        }
        k += 5;
        skip(&mut k);
        s.get(k)
            .filter(|c| !is_space(**c))
            .map(|_| s[j..e + 1 + n].iter().collect())
    })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}

/// Python's `s[a:b]` where `b` may be `-1` from a failed `find`.
fn slice_to(line: &[u8], a: usize, close: Option<usize>) -> &[u8] {
    let b = close.unwrap_or(line.len().saturating_sub(1));
    line.get(a..b.max(a)).unwrap_or_default()
}

/// The leading ASCII digits of `line[a:a + 12]`.
fn digits_at(line: &[u8], a: usize) -> Option<i64> {
    let w = line.get(a..(a + 12).min(line.len()))?;
    let n = w.iter().take_while(|b| b.is_ascii_digit()).count();
    std::str::from_utf8(&w[..n]).ok()?.parse().ok()
}

/// `_count(line, key)`: the last `"key":N`, 0 when absent.
fn count(line: &[u8], key: &[u8]) -> i64 {
    rfind(line, key)
        .and_then(|k| digits_at(line, k + key.len()))
        .unwrap_or(0)
}

/// `_model(line)`.
fn model(line: &[u8]) -> String {
    let Some(j) = find(line, b"\"model\":\"") else {
        return UNKNOWN_MODEL.to_owned();
    };
    let close = line
        .get(j + 9..)
        .and_then(|r| find(r, b"\""))
        .map(|k| k + j + 9);
    let m = String::from_utf8_lossy(slice_to(line, j + 9, close)).into_owned();
    if m.is_empty() {
        UNKNOWN_MODEL.to_owned()
    } else {
        m
    }
}

/// Why: `scan_bytes(cur, data, kind, agent_task, min_ts)`, the one pass over
/// a transcript's new bytes.
/// What: `(bytes consumed, rows)`: complete lines only; an assistant line
/// with an id and `output_tokens` is one row (a repeated id keeps the
/// maximum of each count); its task is the subagent's prompt task, else its
/// own `Task:` tag, else the sticky tag within [`STICKY_S`]. Rows older than
/// `min_ts` are dropped; `cur` carries the sticky tag on.
/// Test: `scan_bytes_matches_python`.
pub fn scan_bytes(
    cur: &mut Sticky,
    data: &[u8],
    kind: &str,
    agent_task: Option<&str>,
    min_ts: f64,
) -> (usize, Vec<ScanRow>) {
    let end = data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let mut rows: Vec<ScanRow> = Vec::new();
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for line in data[..end].split(|b| *b == b'\n') {
        let is_a = find(line, b"\"role\":\"assistant\"").is_some();
        let has_task = find(line, b"Task:").is_some();
        if !is_a && !(has_task && find(line, b"\"role\":\"user\"").is_some()) {
            continue;
        }
        let Some(ts) = rfind(line, b"\"timestamp\":\"")
            .and_then(|i| ts_of(line.get(i + 13..(i + 37).min(line.len()))?))
        else {
            continue;
        };
        let m = if has_task { task_b(line) } else { None };
        if let Some(t) = &m {
            cur.task = Some(t.clone());
            cur.ts = Some(ts);
        }
        if !is_a {
            continue;
        }
        let (Some(j), Some(k)) = (find(line, b"\"id\":\""), rfind(line, b"\"output_tokens\":"))
        else {
            continue;
        };
        let close = line
            .get(j + 6..)
            .and_then(|r| find(r, b"\""))
            .map(|c| c + j + 6);
        let mid = String::from_utf8_lossy(slice_to(line, j + 6, close)).into_owned();
        let Some(tok) = digits_at(line, k + 16).filter(|_| !mid.is_empty()) else {
            continue;
        };
        let usage = [
            count(line, b"\"input_tokens\":"),
            count(line, b"\"cache_read_input_tokens\":"),
            count(line, b"\"cache_creation_input_tokens\":"),
        ];
        let mdl = model(line);
        if let Some(r) = seen.get(&mid).map(|i| &mut rows[*i]) {
            r.out = r.out.max(tok);
            for (a, b) in r.usage.iter_mut().zip(usage) {
                *a = (*a).max(b);
            }
            if r.model == UNKNOWN_MODEL {
                r.model = mdl;
            }
            continue;
        }
        let (raw, origin) = if kind == "agent" {
            (agent_task.map(str::to_owned), "prompt")
        } else if let Some(t) = m {
            (Some(t), "line")
        } else if let (Some(t), Some(st)) = (cur.task.as_ref().filter(|t| !t.is_empty()), cur.ts)
            && ts - st <= STICKY_S
        {
            (Some(t.clone()), "sticky")
        } else {
            (None, "")
        };
        if ts >= min_ts {
            seen.insert(mid.clone(), rows.len());
            rows.push(ScanRow {
                mid,
                ts,
                out: tok,
                raw,
                origin,
                usage,
                model: mdl,
            });
        }
    }
    (end, rows)
}

/// Why: `last_return(data)`: what a subagent's FINAL text message handed back.
/// What: its task tag when its last non-empty line is a `Task: <id>@MMDD |
/// done: ...` pulse, [`MALFORMED`] when that line starts `Task:` otherwise,
/// `""` for any other last line, `None` when `data` holds no assistant text.
/// Test: `last_return_matches_python`.
pub fn last_return(data: &[u8]) -> Option<String> {
    let mut ret = None;
    for ln in data.split(|b| *b == b'\n') {
        if find(ln, b"\"role\":\"assistant\"").is_none() {
            continue;
        }
        let Ok(Value::Object(d)) = serde_json::from_slice::<Value>(ln) else {
            continue;
        };
        let text = match d.get("message") {
            Some(Value::Object(m)) => text_of(m.get("content")),
            _ => String::new(),
        };
        let Some(last) = text.split('\n').rev().map(strip).find(|x| !x.is_empty()) else {
            continue;
        };
        let s: Vec<char> = last.chars().collect();
        ret = Some(match pulse(&s) {
            Some(tag) => tag,
            None if last.starts_with("Task:") => MALFORMED.to_owned(),
            None => String::new(),
        });
    }
    ret
}

/// The first line of a transcript, parsed (`b"{}"` when empty).
fn first_message(path: &Path) -> Option<serde_json::Map<String, Value>> {
    use std::io::BufRead as _;
    let mut line = Vec::new();
    std::io::BufReader::new(std::fs::File::open(path).ok()?)
        .read_until(b'\n', &mut line)
        .ok()?;
    if line.is_empty() {
        line.extend_from_slice(b"{}");
    }
    match serde_json::from_slice::<Value>(&line).ok()? {
        Value::Object(d) => match d.get("message") {
            Some(Value::Object(m)) => Some(m.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// `bound_stamp(path)`: the `@MMDD` of the dispatch prompt's `Task:` line.
pub fn bound_stamp(path: &Path) -> Option<String> {
    let m = first_message(path)?;
    let text: Vec<char> = text_of(m.get("content")).chars().take(3000).collect();
    bound(&text).flatten()
}

/// The `.meta.json` beside a `.jsonl` transcript.
fn meta(path: &Path) -> Option<serde_json::Map<String, Value>> {
    let p = path.to_string_lossy();
    let base = p.strip_suffix(".jsonl")?;
    match serde_json::from_slice::<Value>(&std::fs::read(format!("{base}.meta.json")).ok()?).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// `tool_use_id(path)`: the dispatch `toolUseId` in `.meta.json`.
pub fn tool_use_id(path: &Path) -> Option<String> {
    meta(path)?
        .get("toolUseId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// `agent_head(path)`: `(task, agent type, description)` of a subagent.
pub fn agent_head(path: &Path) -> (Option<String>, String, String) {
    let (mut task, mut what) = (None, String::new());
    if let Some(m) =
        first_message(path).filter(|m| m.get("role").and_then(Value::as_str) == Some("user"))
    {
        let prompt: Vec<char> = text_of(m.get("content")).chars().collect();
        let head = &prompt[..prompt.len().min(3000)];
        if let Some((id, end)) = task_line(head) {
            task = Some(id);
            let rest: String = prompt[end..].iter().collect();
            what = rest
                .split('\n')
                .find(|x| !strip(x).is_empty() && !x.starts_with("Goal:"))
                .map(|x| strip(x).to_owned())
                .unwrap_or_default();
        }
    }
    let meta = meta(path).unwrap_or_default();
    let s = |k: &str| {
        meta.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let agent = s("agentType").unwrap_or_else(|| "agent".to_owned());
    let desc: String = s("description").unwrap_or(what).chars().take(160).collect();
    (task, agent, desc)
}
