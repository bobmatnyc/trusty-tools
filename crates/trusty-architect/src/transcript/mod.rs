//! One reader for Claude Code transcript JSONL (#12277).
//!
//! Why: eight Architect scripts read Claude Code transcripts (task_ingest.py,
//! task_tokens.py, token_watch.py, chat_activity.py, chat_turns.py,
//! chat_bg.py, dashboard_feed.py, dream_catchup.py), each with its own copy
//! of the line framing and the record lookups. Their ports read through this
//! module instead, so a transcript format change is fixed once.
//! What: [`read::Tail`] and [`read::parse_chunk`] frame bytes into
//! [`Record`]s the way the scripts do: only complete `\n`-ended lines, a cut
//! first line dropped once, a line that is not JSON counted and skipped, a
//! JSON line that is not an object skipped. [`Record`] answers the lookups
//! the scripts share: `type`, `isSidechain`, `isMeta`, `timestamp` (as
//! [`parse_ts`]), `uuid`, `subtype`, the `message` fields (`role`, `model`,
//! `id`, `content`, `usage`, `stop_reason`), [`text_of`], tool uses and tool
//! results. Python truthiness is kept where the scripts test a flag.
//! Known gaps: a line Python's `json` accepts but `serde_json` refuses (`NaN`,
//! `Infinity`, a lone surrogate escape) is counted bad and skipped; a naive
//! timestamp is UTC (task_tokens.py) where chat_activity.py and
//! token_watch.py use the host's zone; [`parse_ts`] reads the extended ISO
//! forms only, not `YYYYMMDD`; a non-integer usage count reads 0.
//! Test: `transcript_records_match_python_goldens`,
//! `transcript_tail_matches_python_goldens` (tests/transcript_parity.rs).

pub mod read;
mod ts;

use serde_json::{Map, Value};

pub use read::{Chunk, Tail, TranscriptError, parse_chunk, read_file};
pub use ts::parse_ts;

use crate::self_ctx::truthy;

/// One transcript line that parsed as a JSON object.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// Byte offset of the line's first byte in the file.
    pub offset: u64,
    /// The object as written.
    pub value: Map<String, Value>,
}

/// One `tool_use` block of an assistant message.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolUse<'a> {
    /// `id`, `""` when absent.
    pub id: &'a str,
    /// `name`, `"?"` when absent or empty (chat_activity.py).
    pub name: &'a str,
    /// `input` when it is an object.
    pub input: Option<&'a Map<String, Value>>,
}

/// `usage_counts(u)` of task_tokens.py.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// `input_tokens`.
    pub input: u64,
    /// `output_tokens`.
    pub output: u64,
    /// 5-minute cache writes: `cache_creation.ephemeral_5m_input_tokens`,
    /// else `cache_creation_input_tokens` less the 1-hour writes.
    pub cache_5m: u64,
    /// `cache_creation.ephemeral_1h_input_tokens`.
    pub cache_1h: u64,
    /// `cache_read_input_tokens`.
    pub cache_read: u64,
}

fn count(v: Option<&Value>) -> u64 {
    v.and_then(Value::as_u64).unwrap_or(0)
}

/// The plain text of a message content: a string as is, a list's `text`
/// blocks joined by `\n`, anything else `""` (chat_activity.py `_text`).
pub fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(Value::as_object)
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .map(|b| b.get("text").and_then(Value::as_str).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

impl Record {
    fn str_field(&self, key: &str) -> Option<&str> {
        self.value.get(key).and_then(Value::as_str)
    }

    fn flag(&self, key: &str) -> bool {
        self.value.get(key).is_some_and(truthy)
    }

    /// `type` (`user`, `assistant`, `system`, `attachment`, ...).
    pub fn kind(&self) -> Option<&str> {
        self.str_field("type")
    }

    /// `isSidechain`, truthy.
    pub fn is_sidechain(&self) -> bool {
        self.flag("isSidechain")
    }

    /// `isMeta`, truthy.
    pub fn is_meta(&self) -> bool {
        self.flag("isMeta")
    }

    /// `timestamp`, `""` when absent or not a string.
    pub fn timestamp(&self) -> &str {
        self.str_field("timestamp").unwrap_or("")
    }

    /// [`parse_ts`] of [`Record::timestamp`].
    pub fn epoch(&self) -> Option<f64> {
        parse_ts(self.timestamp())
    }

    /// `uuid`.
    pub fn uuid(&self) -> Option<&str> {
        self.str_field("uuid")
    }

    /// `subtype` (a system record's `turn_duration`, `compact_boundary`).
    pub fn subtype(&self) -> Option<&str> {
        self.str_field("subtype")
    }

    /// `message` when it is an object.
    pub fn message(&self) -> Option<&Map<String, Value>> {
        self.value.get("message").and_then(Value::as_object)
    }

    fn message_str(&self, key: &str) -> Option<&str> {
        self.message()?.get(key).and_then(Value::as_str)
    }

    /// `message.role`.
    pub fn role(&self) -> Option<&str> {
        self.message_str("role")
    }

    /// `message.model` (`<synthetic>` marks a harness error).
    pub fn model(&self) -> Option<&str> {
        self.message_str("model")
    }

    /// `message.stop_reason`.
    pub fn stop_reason(&self) -> Option<&str> {
        self.message_str("stop_reason")
    }

    /// `message.content`.
    pub fn content(&self) -> Option<&Value> {
        self.message()?.get("content")
    }

    /// [`text_of`] the content.
    pub fn text(&self) -> String {
        self.content().map(text_of).unwrap_or_default()
    }

    /// `message.id or uuid`: the key that counts a streamed message once
    /// (token_watch.py, task_tokens.py).
    pub fn message_id(&self) -> Option<&str> {
        self.message_str("id")
            .filter(|s| !s.is_empty())
            .or_else(|| self.uuid().filter(|s| !s.is_empty()))
    }

    fn blocks(&self, kind: &'static str) -> impl Iterator<Item = &Map<String, Value>> {
        self.content()
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .filter(move |b| b.get("type").and_then(Value::as_str) == Some(kind))
    }

    /// True when the content holds a `tool_result` block.
    pub fn has_tool_result(&self) -> bool {
        self.blocks("tool_result").next().is_some()
    }

    /// The `tool_use_id` of each `tool_result` block, in order.
    pub fn tool_result_ids(&self) -> Vec<&str> {
        self.blocks("tool_result")
            .map(|b| b.get("tool_use_id").and_then(Value::as_str).unwrap_or(""))
            .collect()
    }

    /// The `tool_use` blocks of an assistant record, in order.
    pub fn tool_uses(&self) -> Vec<ToolUse<'_>> {
        if self.kind() != Some("assistant") {
            return Vec::new();
        }
        self.blocks("tool_use")
            .map(|b| ToolUse {
                id: b.get("id").and_then(Value::as_str).unwrap_or(""),
                name: b
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("?"),
                input: b.get("input").and_then(Value::as_object),
            })
            .collect()
    }

    /// A typed prompt: a `user` record, not meta, not a tool result
    /// (chat_turns.py, task_tokens.py).
    pub fn is_prompt(&self) -> bool {
        self.kind() == Some("user") && !self.is_meta() && !self.has_tool_result()
    }

    /// `message.usage` as task_tokens.py's `usage_counts`, when an object.
    pub fn usage(&self) -> Option<Usage> {
        let u = self.message()?.get("usage")?.as_object()?;
        let cc = u.get("cache_creation").and_then(Value::as_object);
        let cache_1h = count(cc.and_then(|c| c.get("ephemeral_1h_input_tokens")));
        let cache_5m = match cc.and_then(|c| c.get("ephemeral_5m_input_tokens")) {
            Some(v) if !v.is_null() => count(Some(v)),
            _ => count(u.get("cache_creation_input_tokens")).saturating_sub(cache_1h),
        };
        Some(Usage {
            input: count(u.get("input_tokens")),
            output: count(u.get("output_tokens")),
            cache_5m,
            cache_1h,
            cache_read: count(u.get("cache_read_input_tokens")),
        })
    }
}
