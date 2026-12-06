//! Turning one local file into the bytes that are uploaded (#12739).
//!
//! Why: the archive keeps prompts and responses, never tool output, and never
//! a credential. Both rules apply to the exact bytes handed to the
//! destination, so they live in one function per source kind.
//! What: [`transcript_body`] keeps only the `text` blocks of `user` and
//! `assistant` records of a Claude Code transcript; [`prompt_log_body`] keeps
//! every prompt-log record. Both run every string through
//! [`trusty_common::credentials::shape_redact::redact`] before serialising, then run the
//! serialised line through it again. [`first_timestamp`] reads the date a
//! transcript's key is filed under.
//! Test: `body_tests.rs`.
//!
//! # Transcript shapes (Claude Code, verified against a local transcript)
//!
//! One JSON object per line, discriminated by `type`. `user` and `assistant`
//! records carry `message.content`: a plain string (a typed user prompt) or an
//! array of blocks whose `type` is `text`, `tool_use`, `tool_result` or
//! `thinking`. A `user` record carrying a tool result also has a top-level
//! `toolUseResult`. Every other record type — `attachment`,
//! `file-history-snapshot`, `system`, `queue-operation` and the rest — is
//! dropped whole, as are `tool_use`, `tool_result` and `thinking` blocks.
//! Records Claude Code writes itself (`isMeta`, `isCompactSummary`) are
//! dropped, and so is user text that is a slash-command echo or local command
//! output (`<command-name>`, `<local-command-stdout>`, `<bash-stdout>`).

use serde_json::{Map, Value};
use trusty_common::credentials::shape_redact::redact;

/// Record fields copied to the archived line, when present and scalar.
const KEPT_FIELDS: &[&str] = &[
    "type",
    "uuid",
    "parentUuid",
    "timestamp",
    "sessionId",
    "isSidechain",
];

/// User text starting with one of these is command echo, not a prompt (M2).
const COMMAND_ECHO_PREFIXES: &[&str] =
    &["<local-command-stdout>", "<bash-stdout>", "<command-name>"];

/// The archived form of a transcript: text blocks of user and assistant
/// records only, one JSON object per line, every string redacted.
///
/// What: for each line that parses as a `user` or `assistant` record, collects
/// the `text` of its text blocks (a string `content` counts as one text
/// block). A record with no text is dropped. The output record is
/// `{type, uuid, parentUuid, timestamp, sessionId, isSidechain, model?,
/// content: [{type: "text", text}]}`; nothing else from the source survives.
/// Test: `transcript_keeps_only_user_and_assistant_text`,
/// `seeded_secret_never_reaches_the_body`.
pub fn transcript_body(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let Ok(Value::Object(record)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = record.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("user" | "assistant")) || is_synthetic(&record) {
            continue;
        }
        let mut texts = text_blocks(record.get("message"));
        if kind == Some("user") {
            // #12739 (M2): local command echo and output are not prompts.
            texts.retain(|t| !is_command_echo(t));
        }
        if texts.is_empty() {
            continue;
        }
        let mut kept = Map::new();
        for field in KEPT_FIELDS {
            if let Some(v) = record
                .get(*field)
                .filter(|v| !v.is_object() && !v.is_array())
            {
                kept.insert((*field).to_string(), v.clone());
            }
        }
        if let Some(model) = record
            .get("message")
            .and_then(|m| m.get("model"))
            .and_then(Value::as_str)
        {
            kept.insert("model".to_string(), Value::String(model.to_string()));
        }
        let content = texts
            .into_iter()
            .map(|t| serde_json::json!({"type": "text", "text": t}))
            .collect();
        kept.insert("content".to_string(), Value::Array(content));
        push_redacted_line(&mut out, Value::Object(kept));
    }
    out
}

/// The archived form of a prompt-log file: every record, every string redacted.
///
/// What: a line that parses as JSON has every string value (and key) redacted,
/// is re-serialised, and the line is redacted again. A line that does not
/// parse is redacted as raw text. Blank lines are dropped.
/// Test: `prompt_log_secret_never_reaches_the_body`.
pub fn prompt_log_body(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Value>(line) {
            Ok(value) => push_redacted_line(&mut out, value),
            Err(_) => {
                out.push_str(&redact(line).text);
                out.push('\n');
            }
        }
    }
    out
}

/// The first `timestamp` string of a transcript, as written.
///
/// Why: a session is filed under the day it started, so resuming it later
/// overwrites one object instead of scattering copies across days.
/// Test: `first_timestamp_skips_records_without_one`.
pub fn first_timestamp(raw: &str) -> Option<String> {
    raw.lines().find_map(|line| {
        let value: Value = serde_json::from_str(line).ok()?;
        value.get("timestamp")?.as_str().map(str::to_string)
    })
}

/// A record Claude Code wrote itself: a meta caveat or a compaction summary.
fn is_synthetic(record: &Map<String, Value>) -> bool {
    ["isMeta", "isCompactSummary"]
        .iter()
        .any(|flag| record.get(*flag).and_then(Value::as_bool) == Some(true))
}

/// User text that is a slash-command echo or local command output.
fn is_command_echo(text: &str) -> bool {
    COMMAND_ECHO_PREFIXES
        .iter()
        .any(|p| text.trim_start().starts_with(p))
}

/// The text of every text block in `message.content`.
fn text_blocks(message: Option<&Value>) -> Vec<String> {
    match message.and_then(|m| m.get("content")) {
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Redact every string in `value`, serialise it, redact the line, append it.
///
/// Why: the detectors read decoded text; a JSON-escaped credential
/// (`password=\"…\"`) can slip past a pass over the serialised line alone. The
/// second pass covers anything the serialisation itself put together.
fn push_redacted_line(out: &mut String, mut value: Value) {
    redact_value(&mut value);
    // A `Value` has string keys only, so serialising it cannot fail.
    let line = serde_json::to_string(&value).expect("a serde_json::Value always serialises");
    out.push_str(&redact(&line).text);
    out.push('\n');
}

/// Redact every string (and object key) inside `value`, in place.
fn redact_value(value: &mut Value) {
    match value {
        Value::String(s) => *s = redact(s).text,
        Value::Array(items) => items.iter_mut().for_each(redact_value),
        Value::Object(map) => {
            let taken = std::mem::take(map);
            for (k, mut v) in taken {
                redact_value(&mut v);
                map.insert(redact(&k).text, v);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "body_tests.rs"]
mod tests;
