//! The port of the Architect's `scripts/turn_record.py` Stop hook (#12599).
//!
//! Why: AC1 of #12599: the Architect's `.claude/settings.json` names only
//! `trusty-architect-hooks`. The Architect added `turn_record.py` as a second
//! Stop entry after the PR 5 cut-over, because the router had
//! no built-in for it; this is that built-in (rule `turn-record-stop`).
//! What: [`run`] reads the Stop payload and tails the transcript (1, 4, then
//! 16 MiB from its end, until the turn's prompt is inside). Over the records
//! after the last prompt it sums the usage once per message id and collects
//! the task ids: the last ```` ```il ```` block's `task:` first, then each
//! `Task: <id>` token in text and tool inputs, first seen first. It appends
//! one line to `<dir>/turns.jsonl`, keys in the script's order. A subagent's
//! Stop, or a turn with no assistant record, writes nothing. It prints
//! nothing; an error is kept in [`Outcome::error`] (fail open, as the
//! script's bare `except`).
//! Test: `a_routed_stop_appends_the_turn_record_line`,
//! `an_owner_turn_records_only_its_own_tasks`, `a_subagent_stop_records_nothing`
//! (tests/hooks_turn_record.rs), `turn_record_tests.rs`.

use std::io::{Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::hooks::pending_dedupe::{DAILY_RECONCILE, SELF_CLEAR_RESUME};
use crate::hooks::py::non_owner;
use crate::hooks::{HookError, Outcome, stdin_text};
use crate::il::Json;
use crate::pystr::{lstrip, splitlines, strip};
use crate::secondary::sender;
use crate::tasks::track::tag::{b34, find_tasks};

/// `CHUNKS`: how much of the transcript end each read takes.
pub const CHUNKS: [u64; 3] = [1 << 20, 4 << 20, 16 << 20];
/// The session when neither `TURN_RECORD_SESSION` nor tmux names one.
pub const DEFAULT_SESSION: &str = "tm-architect";

/// What [`run`] reads besides the payload.
pub struct Context<'a> {
    /// The process environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The directory a relative `transcript_path` resolves against.
    pub cwd: &'a Path,
    /// Where `turns.jsonl` is appended.
    pub dir: &'a Path,
    /// The clock, epoch seconds.
    pub now: f64,
    /// The tmux session of a pane.
    pub pane_session: &'a dyn Fn(&str) -> Option<String>,
}

/// Python truthiness of a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `tail_records(path, size)`: the objects parsed from the last `size`
/// bytes, and whether the read reached the file start.
fn tail_records(path: &Path, size: u64) -> Result<(Vec<Value>, bool), HookError> {
    let read_err = |e: std::io::Error| HookError::Read {
        path: path.to_path_buf(),
        msg: e.to_string(),
    };
    let mut f = std::fs::File::open(path).map_err(read_err)?;
    let end = f.seek(SeekFrom::End(0)).map_err(read_err)?;
    let start = end.saturating_sub(size);
    f.seek(SeekFrom::Start(start)).map_err(read_err)?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).map_err(read_err)?;
    // The first line of a partial read is cut in the middle.
    let skip = usize::from(start > 0);
    let out = data
        .split(|b| *b == b'\n')
        .skip(skip)
        .filter(|ln| !ln.trim_ascii().is_empty())
        .filter_map(|ln| serde_json::from_slice::<Value>(ln).ok())
        .filter(Value::is_object)
        .collect();
    Ok((out, start == 0))
}

/// `prompt_text(rec)`: a user message's or queued command's prompt, `""`
/// for any other record. `Err` where the script raises.
fn prompt_text(rec: &Value) -> Result<String, String> {
    let content = match rec.get("type").and_then(Value::as_str) {
        Some("attachment") => match rec.get("attachment") {
            Some(a @ Value::Object(_)) if a.get("type") == Some(&Value::from("queued_command")) => {
                a.get("prompt")
            }
            _ => None,
        },
        Some("user") if !truthy(rec.get("isMeta")) => match rec.get("message") {
            Some(m @ Value::Object(_)) => m.get("content"),
            m if !truthy(m) => None,
            _ => return Err("user message is not an object".to_owned()),
        },
        _ => return Ok(String::new()),
    };
    let text = match content {
        Some(Value::Array(blocks)) => {
            let tool_result = blocks
                .iter()
                .any(|b| b.get("type") == Some(&Value::from("tool_result")));
            if tool_result {
                return Ok(String::new());
            }
            let mut parts = Vec::new();
            for b in blocks.iter().filter(|b| b.is_object()) {
                if b.get("type") != Some(&Value::from("text")) {
                    continue;
                }
                match b.get("text") {
                    None => parts.push(""),
                    Some(Value::String(s)) => parts.push(s.as_str()),
                    Some(_) => return Err("text block is not a string".to_owned()),
                }
            }
            parts.join("\n")
        }
        Some(Value::String(s)) => s.clone(),
        _ => return Ok(String::new()),
    };
    Ok(if strip(&text).is_empty() {
        String::new()
    } else {
        text
    })
}

/// `turn_records(path)`: the prompt text and the records after the last prompt.
fn turn_records(path: &Path) -> Result<(String, Vec<Value>), HookError> {
    let mut recs = Vec::new();
    for size in CHUNKS {
        let (read, whole) = tail_records(path, size)?;
        recs = read;
        let mut last = None;
        for (i, r) in recs.iter().enumerate() {
            let p = prompt_text(r).map_err(HookError::Raised)?;
            if !p.is_empty() {
                last = Some((i, p));
            }
        }
        if let Some((i, p)) = last {
            return Ok((p, recs.split_off(i + 1)));
        }
        if whole {
            break;
        }
    }
    Ok((String::new(), recs))
}

/// Every string inside a JSON value (object values, not keys), in order.
fn strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// `ID_RE.match(s)`: an `IL_ID` or `DASH_ID` at the start of `s`.
fn id_prefix(s: &str) -> Option<String> {
    let t: Vec<char> = s.chars().collect();
    if t.first().is_some_and(char::is_ascii_lowercase) {
        let run = t[1..]
            .iter()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            .count();
        let d = 1 + run;
        let il = (1..=7).contains(&run)
            && t.get(d) == Some(&'-')
            && t.get(d + 1) == Some(&'T')
            && t.get(d + 2).is_some_and(|c| b34(*c))
            && t.get(d + 3).is_some_and(|c| b34(*c));
        return il.then(|| t[..d + 4].iter().collect());
    }
    if t.first() != Some(&'T') {
        return None;
    }
    let n = t[1..].iter().take_while(|c| b34(**c)).count().min(4);
    (n >= 2).then(|| t[..=n].iter().collect())
}

/// The bodies of ``FENCE.findall(text)``: `` ```il[ \t]*\n(.*?)``` ``, dot-all.
fn fences(text: &str) -> Vec<&str> {
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some(p) = text[i..].find("```il").map(|p| p + i) {
        let after = &text[p + 5..];
        let pad = after.len() - after.trim_start_matches([' ', '\t']).len();
        let body = p + 5 + pad + 1;
        let close = after[pad..]
            .starts_with('\n')
            .then(|| text[body..].find("```"))
            .flatten();
        match close {
            Some(c) => {
                out.push(&text[body..body + c]);
                i = body + c + 3;
            }
            None => i = p + 1,
        }
    }
    out
}

/// `il_task(text)`: the id on the `task:` line of the last il block.
pub fn il_task(text: &str) -> Option<String> {
    let last = *fences(text).last()?;
    splitlines(last)
        .into_iter()
        .find_map(|ln| {
            let (k, v) = ln.split_once(':')?;
            (strip(k) == "task").then(|| id_prefix(strip(v)))
        })
        .flatten()
}

/// `owner_turn` of the record: a non-empty prompt that is no automated
/// bracket or channel line, no `<` or `/` command, no self-clear resume, no
/// daily reconcile and no secondary user's message. The footer cycle counts
/// the turns this rejects. #13886: only such a prompt ends the secondary guard's
/// tool limits.
/// Test: `an_owner_turn_records_only_its_own_tasks`,
/// `a_secondary_user_turn_is_no_owner_turn`,
/// `owner_replies_are_unchanged_by_the_cycle`,
/// `only_an_owner_prompt_clears_the_limits`.
pub(crate) fn owner_prompt(prompt: &str) -> bool {
    let p = lstrip(prompt);
    !p.is_empty()
        && !non_owner(p)
        && !sender::marked(p) // #13871: a secondary user is not the owner.
        && !["<", "/", SELF_CLEAR_RESUME, DAILY_RECONCILE]
            .iter()
            .any(|s| p.starts_with(s))
}

/// `summarize(prompt, recs)`: the record fields after `transcript`, in the
/// script's order; `None` for a turn with no assistant record. `guarded`, or
/// a guard marker in the prompt's hook context, is no owner turn (#13875).
fn summarize(
    prompt: &str,
    guarded: bool,
    recs: &[Value],
) -> Result<Option<Vec<(String, Json)>>, String> {
    let mut usage: Vec<(String, &Value)> = Vec::new();
    let (mut last_uuid, mut tasks, mut il) = (None::<&Value>, Vec::<String>::new(), None);
    let see = |text: &str, tasks: &mut Vec<String>| {
        for id in find_tasks(text) {
            if !tasks.contains(&id) {
                tasks.push(id);
            }
        }
    };
    for r in recs {
        let Some(m @ Value::Object(_)) = r.get("message") else {
            continue;
        };
        if r.get("type") != Some(&Value::from("assistant")) {
            continue;
        }
        if truthy(r.get("uuid")) {
            last_uuid = r.get("uuid");
        }
        if let Some(u @ Value::Object(_)) = m.get("usage") {
            // Blocks of one message repeat its usage: keep one per id.
            let key = if truthy(m.get("id")) {
                m.get("id")
            } else {
                r.get("uuid")
            };
            let key = key.map_or_else(|| "null".to_owned(), Value::to_string);
            match usage.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = u,
                None => usage.push((key, u)),
            }
        }
        let blocks: Vec<Value> = match m.get("content") {
            Some(Value::String(s)) => vec![serde_json::json!({"type": "text", "text": s})],
            Some(Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        for b in blocks.iter().filter(|b| b.is_object()) {
            match b.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = match b.get("text") {
                        None => "",
                        Some(Value::String(s)) => s.as_str(),
                        Some(_) => return Err("text block is not a string".to_owned()),
                    };
                    il = il_task(text).or(il);
                    see(text, &mut tasks);
                }
                Some("tool_use") => {
                    let mut found = Vec::new();
                    if let Some(input) = b.get("input") {
                        strings(input, &mut found);
                    }
                    found.into_iter().for_each(|s| see(s, &mut tasks));
                }
                _ => {}
            }
        }
    }
    let Some(turn) = last_uuid else {
        return Ok(None);
    };
    if let Some(id) = &il {
        tasks.retain(|t| t != id);
        tasks.insert(0, id.clone());
    }
    let mut tok = [0_i64; 4];
    let names = [
        "input_tokens",
        "output_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ];
    for (_, u) in &usage {
        for (slot, name) in tok.iter_mut().zip(names) {
            *slot += u.get(name).and_then(Value::as_i64).unwrap_or(0);
        }
    }
    // #13875: the prompt itself never names a guarded sender.
    let owner = owner_prompt(prompt) && !guarded && !recs.iter().any(sender::marks);
    let primary = il.or_else(|| tasks.first().cloned());
    let tokens = ["input", "output", "cache_read", "cache_create"]
        .iter()
        .zip(tok)
        .map(|(k, v)| ((*k).to_owned(), Json::Int(v)))
        .collect();
    Ok(Some(vec![
        ("turn".to_owned(), to_json(turn)),
        (
            "tasks".to_owned(),
            Json::Arr(tasks.into_iter().map(Json::Str).collect()),
        ),
        ("primary".to_owned(), primary.map_or(Json::Null, Json::Str)),
        ("owner_turn".to_owned(), Json::Bool(owner)),
        ("tokens".to_owned(), Json::Obj(tokens)),
    ]))
}

/// A `serde_json` value as the crate's order-keeping [`Json`].
fn to_json(v: &Value) -> Json {
    match v {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Json::Float(n.as_f64().unwrap_or(0.0)), Json::Int),
        Value::String(s) => Json::Str(s.clone()),
        Value::Array(a) => Json::Arr(a.iter().map(to_json).collect()),
        Value::Object(o) => Json::Obj(o.iter().map(|(k, x)| (k.clone(), to_json(x))).collect()),
    }
}

/// `session_name()`: `TURN_RECORD_SESSION`, else the tmux session of
/// `TMUX_PANE`, else [`DEFAULT_SESSION`].
fn session_name(ctx: &Context) -> String {
    let set = |k: &str| (ctx.env)(k).filter(|v| !v.is_empty());
    if let Some(s) = set("TURN_RECORD_SESSION") {
        return s;
    }
    set("TMUX_PANE")
        .and_then(|p| (ctx.pane_session)(&p))
        .map(|s| strip(&s).to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SESSION.to_owned())
}

/// The full line for a Stop payload, or `None` (subagent, no assistant record).
fn record(stdin: &[u8], guarded: bool, ctx: &Context) -> Result<Option<String>, HookError> {
    let hook: Value = serde_json::from_str(stdin_text(stdin)?)
        .map_err(|e| HookError::InputJson(e.to_string()))?;
    if !hook.is_object() {
        return Err(HookError::InputShape("non-object"));
    }
    if truthy(hook.get("agent_id")) {
        return Ok(None);
    }
    let path = hook
        .get("transcript_path")
        .and_then(Value::as_str)
        .ok_or(HookError::TranscriptPath)?;
    let path: PathBuf = ctx.cwd.join(path);
    let (prompt, recs) = turn_records(&path)?;
    let Some(fields) = summarize(&prompt, guarded, &recs).map_err(HookError::Raised)? else {
        return Ok(None);
    };
    let ts = chrono::DateTime::from_timestamp(ctx.now.floor() as i64, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .ok_or_else(|| HookError::Raised(format!("clock {} is out of range", ctx.now)))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut line = vec![
        ("ts".to_owned(), Json::Str(ts)),
        ("session".to_owned(), Json::Str(session_name(ctx))),
        ("transcript".to_owned(), Json::Str(name)),
    ];
    line.extend(fields);
    Ok(Some(Json::Obj(line).dump_spaced()))
}

/// Why: the router's `turn_record` built-in (module doc).
/// What: appends the line [`record`] builds to `<ctx.dir>/turns.jsonl`,
/// creating the directory. Prints nothing; an error is kept, not printed.
/// Test: `a_routed_stop_appends_the_turn_record_line` (tests/hooks_turn_record.rs).
pub fn run(stdin: &[u8], ctx: &Context) -> Outcome {
    run_guarded(stdin, false, ctx)
}

/// Why: #13875: a turn the secondary guard brought in was recorded as the
/// owner's. What: [`run`]; `guarded` (the guard's request is live, or that
/// cannot be ruled out) records `owner_turn` false.
/// Test: `either_trace_of_a_guarded_request_is_enough_at_stop`.
pub fn run_guarded(stdin: &[u8], guarded: bool, ctx: &Context) -> Outcome {
    let r = record(stdin, guarded, ctx).and_then(|line| {
        let Some(line) = line else {
            return Ok(None);
        };
        let file = ctx.dir.join("turns.jsonl");
        let write_err = |e: std::io::Error| HookError::Write {
            path: file.clone(),
            msg: e.to_string(),
        };
        std::fs::create_dir_all(ctx.dir).map_err(write_err)?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()))
            .map_err(write_err)?;
        Ok(None)
    });
    Outcome::from_result(r)
}

#[cfg(test)]
#[path = "turn_record_tests.rs"]
mod tests;
