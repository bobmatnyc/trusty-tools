//! Match, count and Slack claims on a turn with attached files (#14330).
//!
//! Why: an answer that reads a log or a picture may state a count or name
//! Slack with no tool call behind it. It is correct, so it is not replaced;
//! the owner still learns that no live source was read.
//! What: [`verdict`] says, for one claim the guards of [`super::store_claims`]
//! would replace, whether the answer is replaced, stands, or stands with
//! [`with_line`]. The line is the engine's own: replay and recall drop it
//! ([`without_line`]).
//! Test: `super::tests::attachments_guard_tests` — the whole module.

use std::sync::LazyLock;

use regex::Regex;

use super::live_state::ToolCallRecord;
use super::owner_turns::owner_question;
use super::source_labels::live_sources;
use super::writing::with_note;

/// The line under a kept answer when one file was sent.
pub(crate) const FROM_FILE: &str =
    "No live source was read for this; it can only come from the attached file.";

/// The line under a kept answer when several files were sent.
pub(crate) const FROM_FILES: &str =
    "No live source was read for this; it can only come from the attached files.";

/// A sentence that says it speaks of the file.
static FILE_NAMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:files?|attach(?:ed|ments?)|pictures?|images?|photos?|screenshots?|logs?|csv)\b",
    )
    .expect("static regex")
});

/// What becomes of an answer holding one claim no tool result backs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Replaced, as on a turn without files.
    Replace,
    /// Kept, with [`with_line`].
    KeepWithLine,
    /// Kept as it is.
    Keep,
}

/// Whether the tool `name` reads or changes the live `source`, a word of
/// [`live_sources`].
fn is_tool_of(source: &str, name: &str) -> bool {
    let parts: &[&str] = match source {
        "calendar" => &["calendar", "event", "agenda", "meeting"],
        "gmail" | "mail" | "email" | "inbox" => &["mail"],
        "task" | "tasks" => &["task", "agenda"],
        "drive" => &["drive", "workspace_edit"],
        other => &[other],
    };
    let name = name.to_lowercase();
    parts.iter().any(|p| name.contains(p))
}

/// The [`Verdict`] on the unbacked claim `sentence` of `answer`.
///
/// Why: with a file, only a tool of the claim's own source can disprove the
/// claim; a failed calendar says nothing about a web server in a log.
/// What: a sentence naming live sources is replaced when a tool of one of
/// them was called, else kept with the line. One naming none is replaced when
/// a call failed and it does not name the file; else it is kept, with the
/// line if the question or the rest of the answer names a live source.
/// Test: `super::tests::attachments_guard_tests::a_correct_answer_about_a_file_is_kept_with_the_line`,
/// `super::tests::attachments_guard_tests::only_a_tool_of_the_named_source_decides`.
pub(super) fn verdict(
    sentence: &str,
    answer: &str,
    question: &str,
    calls: &[ToolCallRecord],
) -> Verdict {
    let named = live_sources(sentence);
    if !named.is_empty() {
        let called = |s: &&str| calls.iter().any(|c| is_tool_of(s, &c.name));
        return if named.iter().any(called) {
            Verdict::Replace
        } else {
            Verdict::KeepWithLine
        };
    }
    if calls.iter().any(|c| !c.ok) && !FILE_NAMED.is_match(sentence) {
        return Verdict::Replace;
    }
    if live_sources(owner_question(question)).is_empty() && live_sources(answer).is_empty() {
        Verdict::Keep
    } else {
        Verdict::KeepWithLine
    }
}

/// Whether `answer` holds the line.
pub(super) fn has_line(answer: &str) -> bool {
    answer.contains(FROM_FILE) || answer.contains(FROM_FILES)
}

/// `answer` with the line for `files` sent files after its last paragraph,
/// before a closing thread-name line; unchanged when it holds the line.
pub(super) fn with_line(answer: &str, files: usize) -> String {
    if has_line(answer) {
        return answer.to_string();
    }
    with_note(answer, if files > 1 { FROM_FILES } else { FROM_FILE })
}

/// `answer` without the line, for a later ask: it is no word of the model.
/// Test: `super::tests::attachments_guard_tests::a_kept_turn_is_logged_and_replayed_without_the_line`.
pub(super) fn without_line(answer: &str) -> String {
    if !has_line(answer) {
        return answer.to_string();
    }
    let mut rest = answer.to_string();
    for line in [FROM_FILES, FROM_FILE] {
        rest = rest.replace(&format!("\n\n{line}"), "").replace(line, "");
    }
    rest.trim_end().to_string()
}
