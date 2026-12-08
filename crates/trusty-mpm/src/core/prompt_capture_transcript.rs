//! The assistant question a human prompt answers, read from the transcript
//! tail (#9389).
//!
//! Why: a stored prompt such as "yes, option 2" means nothing without the
//! question it answers. The transcript at the payload's `transcript_path` is
//! the only record of that question when the hook fires, and a long session's
//! transcript reaches hundreds of megabytes, so the read is bounded.
//! What: [`preceding_question`] reads at most [`TRANSCRIPT_TAIL_BYTES`] from
//! the end of the transcript and returns the last assistant question, cut to
//! [`QUESTION_MAX_CHARS`], plus the transcript length for a pointer.
//! Test: `prompt_capture_transcript_tests.rs`.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

/// The most of a transcript's tail [`preceding_question`] reads.
pub const TRANSCRIPT_TAIL_BYTES: u64 = 256 * 1024;

/// The most characters of the question a drawer keeps.
pub const QUESTION_MAX_CHARS: usize = 300;

/// The Claude Code tool whose input carries a structured question.
const ASK_TOOL: &str = "AskUserQuestion";

/// What the transcript tail says about the turn before the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTail {
    /// The last assistant question, at most [`QUESTION_MAX_CHARS`] characters.
    pub question: Option<String>,
    /// The transcript's length in bytes when it was read; the pointer offset.
    pub len: u64,
}

/// Read the assistant question that precedes the prompt being submitted.
///
/// Why: see the module doc.
/// What: reads the last [`TRANSCRIPT_TAIL_BYTES`] (dropping a leading partial
/// line) and walks its JSON lines newest first. The first assistant entry
/// with text or an `AskUserQuestion` call decides: its question is the
/// `AskUserQuestion` input's first `question`, else the last paragraph of its
/// text that holds a `?`, else none. Assistant entries with only tool calls or
/// thinking, tool results and non-message lines are passed over. A user entry
/// with typed content (an earlier prompt) ends the walk with no question,
/// except a newest typed user entry equal to `current`: Claude Code may have
/// written the prompt being submitted before the hook runs, so it is passed
/// over once.
///
/// # Errors
///
/// An I/O error opening, seeking or reading the transcript.
/// Test: `the_last_assistant_question_is_found`,
/// `the_read_is_bounded_to_the_tail`, `a_missing_transcript_is_an_error`,
/// `the_current_prompt_already_in_the_transcript_is_passed_over`.
pub fn preceding_question(path: &Path, current: &str) -> std::io::Result<TranscriptTail> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(TRANSCRIPT_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(TRANSCRIPT_TAIL_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let body = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    Ok(TranscriptTail {
        question: question_in_lines(body, current),
        len,
    })
}

/// The question the newest deciding entry of `body` holds; see
/// [`preceding_question`].
fn question_in_lines(body: &str, current: &str) -> Option<String> {
    // #9389 (critic round): the prompt being submitted may already be written.
    let mut newest = true;
    for line in body.lines().rev() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let content = &entry["message"]["content"];
        match entry["type"].as_str() {
            Some("assistant") => {
                if let Some(decided) = assistant_question(content) {
                    return decided.map(|q| cut(&q));
                }
                newest = false;
            }
            Some("user") if is_typed(content) => {
                if !(newest && typed_text(content).trim() == current.trim()) {
                    return None;
                }
                newest = false;
            }
            _ => {}
        }
    }
    None
}

/// `Some(question)` when an assistant entry decides, `None` to keep walking.
fn assistant_question(content: &Value) -> Option<Option<String>> {
    let blocks = content.as_array()?;
    let mut text = String::new();
    let mut decided = false;
    for block in blocks {
        match block["type"].as_str() {
            Some("tool_use") if block["name"].as_str() == Some(ASK_TOOL) => {
                let asked = block["input"]["questions"][0]["question"].as_str();
                if let Some(q) = asked.filter(|q| !q.trim().is_empty()) {
                    return Some(Some(q.trim().to_string()));
                }
            }
            Some("text") => {
                if let Some(t) = block["text"].as_str().filter(|t| !t.trim().is_empty()) {
                    decided = true;
                    text.push_str(t);
                    text.push_str("\n\n");
                }
            }
            _ => {}
        }
    }
    decided.then(|| {
        text.rsplit("\n\n")
            .map(str::trim)
            .find(|para| para.contains('?'))
            .map(str::to_string)
    })
}

/// Whether a user entry's content is typed text rather than tool results.
fn is_typed(content: &Value) -> bool {
    match content {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(blocks) => blocks.iter().any(|b| b["type"].as_str() == Some("text")),
        _ => false,
    }
}

/// The typed text of a user entry's content: the string, or its text blocks.
fn typed_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `text` cut to [`QUESTION_MAX_CHARS`] characters.
fn cut(text: &str) -> String {
    text.chars().take(QUESTION_MAX_CHARS).collect()
}

#[cfg(test)]
#[path = "prompt_capture_transcript_tests.rs"]
mod tests;
