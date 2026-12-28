//! Suggested reply drafts in an answer, with their review flags (#13525).
//!
//! Why: the chat page's editable reply dialog needs each draft the model
//! wrote as data, and the model cannot be held to "no commitment" by
//! instruction (8 fixture rounds), so a check in code marks what the owner
//! should review before he sends anything himself.
//! What: [`for_answer`] finds the drafts in a settled answer
//! ([`extract::drafts_in`]), names the messages and thread each one answers
//! ([`DraftSource`]), and runs [`filter::flags`] over the draft text only, so
//! quoted source in the rest of the digest is never flagged. Flag-and-show:
//! the answer and every draft text are left unchanged, and nothing here
//! writes a store, a pending action, a memory or a task. The daemon sends the
//! result as `AskReply::drafts` (`super::daemon`).
//! Test: `super::tests::reply_drafts_tests` — the fixture corpus, the rules,
//! the wire shape and the no-send registry check.

mod extract;
pub mod filter;

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::live_state::ToolCallRecord;
use super::source_tools::reads_nothing;

pub use filter::FlagRule;

/// One answered ask: the answer, the files it saved and its reply drafts
/// (#12832 Dc4, #13525).
pub type AskOutcome = (String, Vec<String>, Vec<ReplyDraft>);

/// One suggested reply in an answer: a proposal only, never a commitment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyDraft {
    /// The draft text as the answer shows it, blockquote markers removed.
    pub text: String,
    /// The thread and messages the draft answers.
    pub source: DraftSource,
    /// The spans of `text` filter A marks for review: sorted, never overlapping.
    pub flags: Vec<DraftFlag>,
}

/// The thread and messages one draft answers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSource {
    /// The source thread, when a tool result in the turn names it; else null.
    pub thread_id: Option<String>,
    /// The message ids the answer cites for the draft's thread, in order.
    /// Only ids the turn's source text carries are kept; with no source
    /// text, none (#13525).
    pub message_ids: Vec<String>,
}

/// One span of a draft's text that filter A marks for review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftFlag {
    /// First char (Unicode scalar) of the span in the draft text.
    pub start: usize,
    /// One past the last char of the span; `end > start`.
    pub end: usize,
    /// The rule that matched.
    pub rule: FlagRule,
    /// The matched text, equal to the chars `start..end` of the draft text.
    #[serde(rename = "match")]
    pub matched: String,
}

/// The drafts in `answer`, each with its source and flags (#13525).
///
/// Why: the reply that leaves the engine carries the drafts as data, so the
/// page renders the flags and never parses commitments itself.
/// What: every draft [`extract::drafts_in`] finds, in answer order. The
/// source text is the text of this turn's successful tool calls. #13525:
/// with none, it is empty, so every date is flagged and no cited id is
/// verified, so `message_ids` is empty and `thread_id` null. An answer with
/// no draft gives an empty list.
/// Test: `super::tests::reply_drafts_tests::every_must_flag_draft_in_the_corpus_is_flagged`,
/// `super::tests::reply_drafts_tests::no_clean_draft_or_quoted_notification_in_the_corpus_is_flagged`,
/// `super::tests::reply_drafts_tests::each_draft_names_its_cited_messages_and_thread`,
/// `super::tests::reply_drafts_tests::with_no_source_no_cited_id_is_shown_and_every_date_is_flagged`.
pub fn for_answer(answer: &str, calls: &[ToolCallRecord]) -> Vec<ReplyDraft> {
    let source = source_text(calls);
    let source = source.as_deref();
    extract::drafts_in(answer)
        .into_iter()
        .map(|found| {
            // #13525: only an id the fetched source carries is shown.
            let message_ids: Vec<String> = match source {
                Some(text) => found
                    .ids
                    .into_iter()
                    .filter(|id| text.contains(id.as_str()))
                    .collect(),
                None => Vec::new(),
            };
            let thread_id = source.and_then(|text| {
                message_ids
                    .iter()
                    .find_map(|id| thread_of(text, id.as_str()))
            });
            let flags = filter::flags(&found.text, source);
            ReplyDraft {
                text: found.text,
                source: DraftSource {
                    thread_id,
                    message_ids,
                },
                flags,
            }
        })
        .collect()
}

/// The text of every successful call in `calls`, one per line; `None` when
/// no call returned any text.
fn source_text(calls: &[ToolCallRecord]) -> Option<String> {
    let text = calls
        .iter()
        // #13773: a call that reads nothing is no source.
        .filter(|c| c.ok && !reads_nothing(&c.name) && !c.text.trim().is_empty())
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

/// A flat JSON object, as a Gmail search or read result lists each message.
static FLAT_OBJECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[^{}]*\}").expect("static regex"));

/// The `threadId` (or `thread_id`) value inside one flat JSON object.
static THREAD_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(?:threadId|thread_id)"\s*:\s*"([^"]+)""#).expect("static regex")
});

/// The thread of message `id`: the `threadId` of the first flat JSON object
/// in `source` whose `id` is `id`; `None` when no such object names one.
fn thread_of(source: &str, id: &str) -> Option<String> {
    let id_field = Regex::new(&format!(r#""id"\s*:\s*"{}""#, regex::escape(id))).ok()?;
    FLAT_OBJECT
        .find_iter(source)
        .map(|m| m.as_str())
        .filter(|object| id_field.is_match(object))
        .find_map(|object| THREAD_FIELD.captures(object))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}
