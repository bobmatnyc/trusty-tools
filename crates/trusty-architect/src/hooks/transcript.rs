//! The transcript reads of `dash-footer-stop.py`: `last_assistant_text`,
//! `last_prompt` and `_prompt_text` (#12291 W3c-1).
//!
//! Why: the Stop hook judges the reply it is about to let through, and
//! exempts a reply to a dashboard chat post; both read the transcript.
//! What: the file is read as UTF-8 text with Python's universal newlines.
//! [`last_assistant_text`] raises on any line that is not a JSON object
//! (the script's `json.loads` and `rec.get` are unguarded there);
//! [`last_prompt`] skips a line that is not JSON, as the script does, but
//! raises where `_prompt_text` would (a truthy `message` that is not an
//! object, a text block whose `text` is not a string).
//! This is not [`crate::transcript`]: that shared reader skips lines the
//! script raises on, and the hook's fail-open answer depends on the raise.
//! Test: `dash_footer_stop_matches_python_goldens`,
//! `transcript_reads_raise_where_the_script_raises`.

use std::path::{Path, PathBuf};

use crate::hooks::HookError;
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::strip;
use crate::pyval::{get, has, is_str, truthy, type_name};
use crate::secondary::sender;

const REMINDER_OPEN: &str = "<system-reminder>";
const REMINDER_CLOSE: &str = "</system-reminder>";

/// `open(path, encoding="utf-8")` iterated by line: `\r\n` and `\r` read as `\n`.
pub(crate) fn lines(path: &Path) -> Result<Vec<String>, HookError> {
    let bytes = std::fs::read(path).map_err(|e| HookError::Read {
        path: path.to_path_buf(),
        msg: e.to_string(),
    })?;
    let text = String::from_utf8(bytes).map_err(|_| HookError::Encoding(path.to_path_buf()))?;
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    Ok(text.split('\n').map(str::to_owned).collect())
}

pub(crate) fn record_err(path: &Path, line: usize, msg: impl Into<String>) -> HookError {
    HookError::Record {
        path: PathBuf::from(path),
        line,
        msg: msg.into(),
    }
}

/// `"".join(...)` / `"\n".join(...)` of the `text` of each `type: text` block;
/// a non-string `text` is the script's `TypeError`.
pub(crate) fn join_text(blocks: &[PyValue], sep: &str) -> Result<String, String> {
    let mut parts = Vec::new();
    for b in blocks {
        if !matches!(b, PyValue::Dict(_)) || !is_str(get(b, "type"), "text") {
            continue;
        }
        match get(b, "text") {
            None => parts.push(String::new()),
            Some(PyValue::Str(s)) => parts.push(s.clone()),
            Some(v) => {
                return Err(format!(
                    "TypeError: sequence item {}: expected str instance, {} found",
                    parts.len(),
                    type_name(v)
                ));
            }
        }
    }
    Ok(parts.join(sep))
}

/// Why: the Stop hook checks the reply it is about to let through.
/// What: `last_assistant_text(path)`: the text blocks of the last `assistant`
/// record whose `message` is an object, concatenated; a string `content` as
/// is; `""` with no such record. Blank lines (Python `strip`) are skipped;
/// any other line that is not a JSON object is an error.
/// Test: `dash_footer_stop_matches_python_goldens` (`bad-line`, `list-line`,
/// `content-*`, `text-*`), `transcript_reads_raise_where_the_script_raises`.
///
/// # Errors
/// [`HookError::Read`], [`HookError::Encoding`], or [`HookError::Record`]
/// where the script raises.
pub fn last_assistant_text(path: &Path) -> Result<String, HookError> {
    let mut last: Option<PyValue> = None;
    for (i, raw) in lines(path)?.iter().enumerate() {
        let line = strip(raw);
        if line.is_empty() {
            continue;
        }
        let rec = loads(line).map_err(|e| record_err(path, i + 1, e.py_str()))?;
        if !matches!(rec, PyValue::Dict(_)) {
            return Err(record_err(
                path,
                i + 1,
                format!(
                    "AttributeError: '{}' object has no attribute 'get'",
                    type_name(&rec)
                ),
            ));
        }
        if is_str(get(&rec, "type"), "assistant")
            && let Some(msg @ PyValue::Dict(_)) = get(&rec, "message")
        {
            last = Some(msg.clone());
        }
    }
    let Some(last) = last else {
        return Ok(String::new());
    };
    match get(&last, "content") {
        Some(PyValue::Str(s)) => Ok(s.clone()),
        Some(PyValue::List(blocks)) => join_text(blocks, "").map_err(|m| record_err(path, 0, m)),
        // `for b in content or []`: a falsy value is empty, a dict yields its keys.
        None | Some(PyValue::Dict(_)) => Ok(String::new()),
        Some(v) if !truthy(v) => Ok(String::new()),
        Some(v) => Err(record_err(
            path,
            0,
            format!("TypeError: '{}' object is not iterable", type_name(v)),
        )),
    }
}

/// `_REMINDER.sub("", text)`: each `<system-reminder>...</system-reminder>`
/// removed, shortest match first, left to right.
fn drop_reminders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(REMINDER_OPEN) {
        let after = &rest[at + REMINDER_OPEN.len()..];
        let Some(close) = after.find(REMINDER_CLOSE) else {
            break;
        };
        out.push_str(&rest[..at]);
        rest = &after[close + REMINDER_CLOSE.len()..];
    }
    out.push_str(rest);
    out
}

/// Why: a reply to a dashboard chat post is exempt from the footer, so the
/// hook needs the text of the owner-style prompt the reply answers.
/// What: `_prompt_text(rec)`: a `user` record that is not meta, or a
/// `queued_command` attachment, with its content's text (a block list joined
/// by `\n`; `""` when it holds a `tool_result`), reminders removed and
/// stripped; `""` for anything else or for a harness turn starting with `<`.
/// Test: `dash_footer_stop_matches_python_goldens` (`chat-*`, `prompt-*`).
///
/// # Errors
/// The script's `AttributeError` or `TypeError` text.
pub(crate) fn prompt_text(rec: &PyValue) -> Result<String, String> {
    let kind = get(rec, "type");
    let content = if is_str(kind, "attachment") {
        get(rec, "attachment")
            .filter(|a| matches!(a, PyValue::Dict(_)))
            .filter(|a| is_str(get(a, "type"), "queued_command"))
            .and_then(|a| get(a, "prompt"))
    } else if is_str(kind, "user") && !has(rec, "isMeta") {
        match get(rec, "message") {
            Some(m @ PyValue::Dict(_)) => get(m, "content"),
            Some(m) if truthy(m) => {
                return Err(format!(
                    "AttributeError: '{}' object has no attribute 'get'",
                    type_name(m)
                ));
            }
            _ => None,
        }
    } else {
        return Ok(String::new());
    };
    let text = match content {
        Some(PyValue::List(blocks)) => {
            let tool = blocks.iter().any(|b| is_str(get(b, "type"), "tool_result"));
            if tool {
                return Ok(String::new());
            }
            join_text(blocks, "\n")?
        }
        Some(PyValue::Str(s)) => s.clone(),
        _ => String::new(),
    };
    let text = strip(&drop_reminders(&text)).to_owned();
    Ok(if text.starts_with('<') {
        String::new()
    } else {
        text
    })
}

/// Why: see [`prompt_text`].
/// What: `last_prompt(path)`: the last non-empty [`prompt_text`] in the
/// transcript, `""` for none; a line that is not JSON is skipped.
/// Test: `dash_footer_stop_matches_python_goldens` (`chat-*`),
/// `transcript_reads_raise_where_the_script_raises`.
///
/// # Errors
/// [`HookError::Read`], [`HookError::Encoding`], or [`HookError::Record`]
/// where [`prompt_text`] raises.
pub fn last_prompt(path: &Path) -> Result<String, HookError> {
    last_turn(path).map(|(prompt, _)| prompt)
}

/// [`last_prompt`], and whether a hook context after it says the secondary
/// guard brought it in (#13875).
/// Test: `a_guarded_turn_is_recorded_as_no_owner_turn`.
pub(crate) fn last_turn(path: &Path) -> Result<(String, bool), HookError> {
    let (mut last, mut guarded) = (String::new(), false);
    for (i, line) in lines(path)?.iter().enumerate() {
        let Ok(rec) = loads(line) else {
            continue;
        };
        if !matches!(rec, PyValue::Dict(_)) {
            continue;
        }
        let text = prompt_text(&rec).map_err(|m| record_err(path, i + 1, m))?;
        if !text.is_empty() {
            (last, guarded) = (text, false);
        } else if line.contains("UserPromptSubmit")
            && serde_json::from_str::<serde_json::Value>(line).is_ok_and(|v| sender::marks(&v))
        {
            guarded = true;
        }
    }
    Ok((last, guarded))
}
