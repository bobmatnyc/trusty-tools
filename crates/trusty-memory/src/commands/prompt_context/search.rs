//! What the memory search told the hook, and the line it prints (#14232).
//!
//! Why: the hook kept only the recalled rows. A number that no memory holds, a
//! failed search and a slow daemon all looked the same: nothing.
//! What: [`MemorySearch`] is the outcome of one search, and [`with_line`] puts
//! one line above the injection: the daemon's own `note`, what this hook held
//! back, or [`NO_ANSWER`]. Section 5.2 of the hybrid recall design.
//! Test: `search_tests.rs`.

use serde_json::{Value, json};

use super::filter::RecalledDrawer;

/// The line after a failed or late memory search.
pub(super) const NO_ANSWER: &str = "Memory search did not answer this turn.";

/// Most literals sent with one prompt. The daemon looks up 8 and names the
/// others; a pasted log can hold thousands.
const MOST_SENT: usize = 200;

/// Most bytes of the daemon's note the hook prints, a quarter of the
/// injection's limit. The note on eight names of the longest kind fits.
const NOTE_BYTES: usize = super::INJECTION_BYTE_CAP / 4;

/// The outcome of the hook's memory search.
#[derive(Debug, Default)]
pub(super) struct MemorySearch {
    /// The recalled rows, in the daemon's order.
    pub(super) drawers: Vec<RecalledDrawer>,
    /// The search failed: an error, a refusal or a timeout.
    pub(super) unanswered: bool,
    /// The daemon's sentence, when there is something to say.
    pub(super) note: Option<String>,
}

impl MemorySearch {
    /// A search that gave no answer.
    pub(super) fn unanswered() -> Self {
        Self {
            unanswered: true,
            ..Self::default()
        }
    }

    /// The outcome of a search that failed because of `why`.
    ///
    /// Why: with exact lookup off the hook prints what it printed before
    /// #14232, and that was nothing about a failed search.
    /// What: [`Self::unanswered`] when `exact_on`, else an empty search. The
    /// caller reads `exact_on` from `exact_lookup_configured`.
    /// Test: `with_the_switch_off_a_failure_changes_nothing`.
    pub(super) fn failed(exact_on: bool, why: &str) -> Self {
        if !exact_on {
            tracing::debug!("prompt-context memory search failed: {why}");
            return Self::default();
        }
        tracing::warn!("#14232: prompt-context memory search failed: {why}");
        Self::unanswered()
    }

    /// Read the daemon's `text_search`.
    ///
    /// What: the note is kept when the prompt holds a literal or the state is
    /// not `ok`. Without the field no text search was made, and nothing is
    /// claimed.
    /// Test: `the_note_is_kept_for_a_literal_or_a_bad_state`.
    pub(super) fn note_of(response: &Value) -> Option<String> {
        let report = response.get("text_search")?;
        let literals = report.get("exact").and_then(Value::as_array);
        let worth_showing =
            literals.is_some_and(|l| !l.is_empty()) || report["state"].as_str() != Some("ok");
        let note = report["note"].as_str().filter(|n| !n.trim().is_empty());
        if !worth_showing {
            return None;
        }
        // A state that is not `ok` is never silent, whatever the daemon wrote.
        Some(note.unwrap_or("Some memories could not be checked.").into())
    }
}

/// The `memory_recall` call for a prompt; `None` when there is nothing to ask.
///
/// Why: `shaped` is the prompt cut to the embedder's window, which can cut off
/// the number asked for, so the literals come from the full prompt.
/// What: `literals` is sent only when there is one. When shaping left no text,
/// the literals are the question.
/// Test: `the_literals_come_from_the_full_prompt`.
pub(super) fn recall_args(
    palace: &str,
    shaped: &str,
    literals: &[String],
    top_k: usize,
) -> Option<Value> {
    let query = match (shaped.trim().is_empty(), literals.is_empty()) {
        (true, true) => return None,
        (true, false) => literals[..literals.len().min(super::MAX_TOP_K)].join(" "),
        (false, _) => shaped.to_string(),
    };
    let mut args = json!({ "palace": palace, "query": query, "top_k": top_k });
    if !literals.is_empty() {
        args["literals"] = json!(&literals[..literals.len().min(MOST_SENT)]);
    }
    Some(args)
}

/// How many exact matches this hook did not print.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct HeldBack {
    /// Removed by the tag filter or the project filter.
    pub(super) by_filter: usize,
    /// Cut off by the size limit of the injection.
    pub(super) by_size: usize,
}

/// The line about the search, or `None` when there is nothing to say.
///
/// What: a note above [`NOTE_BYTES`] is cut with `…`, so that no daemon can
/// leave the memories without room (#14232).
/// Test: `the_line_counts_what_the_filters_held_back`,
/// `a_very_long_note_never_empties_the_block`.
pub(super) fn search_line(search: &MemorySearch, held: HeldBack) -> Option<String> {
    if search.unanswered {
        return Some(NO_ANSWER.to_string());
    }
    let mut parts: Vec<String> = search.note.iter().map(|note| short_note(note)).collect();
    if held.by_filter > 0 {
        let n = held.by_filter;
        parts.push(format!(
            "{n} of them held back here by the tag or project filter."
        ));
    }
    if held.by_size > 0 {
        let n = held.by_size;
        parts.push(format!(
            "{n} of them cut here by the size limit; call `memory_recall` to read them."
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// `note`, at most [`NOTE_BYTES`] long.
fn short_note(note: &str) -> String {
    if note.len() <= NOTE_BYTES {
        return note.to_string();
    }
    let room = NOTE_BYTES - '\u{2026}'.len_utf8();
    format!("{}\u{2026}", &note[..note.floor_char_boundary(room)])
}

/// Put `line` above `body`.
///
/// Why: the size limit cuts from the end, so a line at the top is never cut.
/// Test: `the_line_stands_above_everything_else`.
pub(super) fn with_line(line: Option<&str>, body: &str) -> String {
    match line {
        None => body.to_string(),
        Some(line) if body.is_empty() => format!("{line}\n"),
        Some(line) => format!("{line}\n\n{body}"),
    }
}

/// Bytes the rest of the injection may use when `line` stands above it.
///
/// What: the injection's limit, less the line and room for the sentence about
/// what the limit cut. Without a line the limit is unchanged.
pub(super) fn room_below(line: Option<&str>) -> usize {
    const SIZE_SENTENCE: usize = 120;
    let used = line.map_or(0, |l| l.len() + SIZE_SENTENCE);
    super::INJECTION_BYTE_CAP.saturating_sub(used)
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod search_tests;
