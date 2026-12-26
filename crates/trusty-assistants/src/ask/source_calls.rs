//! The line under an answer to a source request that no call served (#13309).
//!
//! Why: asked to open a file in Drive and answer yes or no, an assistant said
//! "yes" with no tool call in the turn. The claim guards read the answer's
//! words, and a bare "yes" holds none they look for.
//! What: [`noted`] reads the owner's request, never the answer's wording. When
//! a sentence asks for an act on a named source ([`asked`]) and no call to
//! that source succeeded, the answer stays and gets one line per source: no
//! lookup ran, or none succeeded when a call ran and failed. So a clarifying
//! question or a refusal gets it too; it is true there. The line is set before
//! the turn is stored, so replay reads the same text as the owner.
//! Limits: any successful call to the source counts, and a request that does
//! not name its source gets no line.
//! Test: `super::tests::source_calls_tests` — the whole module.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use super::approval::AskOrigin;
use super::count_claims::NO_TOOL_RESULT;
use super::file_claims::is_tool_of;
use super::live_state::{ToolCallRecord, Turn};
use super::owner_turns::owner_question;
use super::store_claims::NO_SLACK_CALL;
use super::threads::Origin;
use super::writing::with_note;
use super::{AskEngine, AskKind};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

/// Verbs that ask for an act on a source. "Summarize" and "review" are left
/// out: such a request often carries the text itself (#13526).
const ACTS: &str = "find|search|look|open|read|check|list|show|get|fetch|pull|scan|browse|locate|download|count|see if|take a look|have a look|send|add|move|archive|delete|remove|upload|share|schedule|book";

/// A source a request can name.
struct Source {
    /// Its name in the line, and in lower case its word for [`is_tool_of`].
    label: &'static str,
    /// Its names in a request.
    named: Regex,
    /// Parts of its tools' names that [`is_tool_of`] does not know.
    tools: &'static [&'static str],
}

/// The label of [`DOCUMENT`].
const DOCUMENT_LABEL: &str = "document";

/// The connected sources, in the order the lines name them.
static SOURCES: LazyLock<[Source; 4]> = LazyLock::new(|| {
    [
        Source {
            label: "Drive",
            named: regex(
                r"\bDrive\b|(?i:\b(?:google|shared|the|my|team|our|in|on|search|check|from) drive\b|\bgoogle (?:docs?|sheets?|slides?)\b)",
            ),
            tools: &["document", "sheet", "slide", "find_tables"],
        },
        Source {
            label: "mail",
            named: regex(r"(?i)\b(?:gmail|e-?mails?|mails?|inbox(?:es)?|mailbox(?:es)?)\b"),
            tools: &["message_attachments"],
        },
        Source {
            label: "calendar",
            named: regex(r"(?i)\bcalendars?\b"),
            tools: &["free_busy"],
        },
        Source {
            label: "Slack",
            named: regex(r"(?i)\bslack\b"),
            tools: &[],
        },
    ]
});

/// A document wherever it is kept: asked for only when its sentence names no
/// source of [`SOURCES`], so "the document in Drive" is one lookup.
static DOCUMENT: LazyLock<Source> = LazyLock::new(|| Source {
    label: DOCUMENT_LABEL,
    named: regex(r"(?i)\b(?:documents?|docs?)\b"),
    tools: &[
        "doc",
        "drive",
        "sheet",
        "slide",
        "find_tables",
        "workspace_edit",
        "okg_search",
        "markdown",
        "_file",
    ],
});

/// A sentence end, or a line end.
static SENTENCE_END: LazyLock<Regex> = LazyLock::new(|| regex(r"[.?!]+(?:\s+|$)|\n+"));

/// An [`ACTS`] verb where a request puts it: at a clause start, after "can
/// you", or after "use X to".
static ASKS: LazyLock<Regex> = LazyLock::new(|| {
    regex(&format!(
        r"(?i)(?:^\s*|[,;:)*-]\s*|\b(?:and|then|please|now|also|just|first|you|you to)\s+(?:\w+ly\s+)?)(?:{ACTS})\b|^\s*(?:use|try|call|go to)\b.*?\bto\s+(?:{ACTS})\b"
    ))
});

/// A sentence that asks about something, earlier or in general.
static QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^\s*(?:(?:hi|hey|hello|ok|okay|thanks|so|but|and|no|yes)\b(?:(?:\s+\w+)?\s*,)?\s*)?(?:how|why|what|which|who|where|when did|did|does|has|had|was|were|is|are|should|do (?:you|i|we|they)|have (?:you|i|we|they|it))\b",
    )
});

/// A sentence that tells something.
static STATEMENT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^\s*(?:i|we|he|she|they|it|there)\b"));

/// Words that make a telling sentence a request.
static HANDED: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\b(?:you to|please|(?:can|could|would|will) you)\b"));

/// "Can you …", which asks about ability unless it is [`SPECIFIC`].
static ABILITY: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\b(?:can|could) you\b"));

/// A named object, or a word that hands the work over.
static SPECIFIC: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?i)\b(?:the|this|that|these|those|my|our|latest|last|newest|today|tomorrow|please|for|from|about|called|named|and (?:tell|answer|say|give|list|show))\b|["“”`]|\d|\.\w{2,4}\b"#,
    )
});

/// Mail, Slack or document text the request carries itself.
static CARRIED: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:following|pasted|quoted)\s+(?:\w+\s+)?(?:e-?mails?|mails?|slack|documents?|docs?)\b|\b(?:e-?mails?|mails?|slack|documents?|docs?)\s+(?:\w+\s+)?(?:below|above)\b",
    )
});

/// A source word that names something else, as in "email address".
static NOT_THE_SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:e-?mail|mail|calendar|slack|drive) (?:address(?:es)?|poller|server|template|client|code|module|parser|token|app|settings?|time)\b",
    )
});

/// Text between `<<<` and `>>>` lines, as the document editor sends the block
/// to rewrite (`prototype/chat/doc_write_routes.py`): its reply goes into the
/// file, so it gets no line.
static EDITED_TEXT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?ms)^<<<$.*^>>>$"));

/// The sources `question` asks for an act on, each once.
///
/// What: read sentence by sentence; the verb and the source must share one. A
/// question about earlier or in general, a statement and a question of
/// ability that names no object ask for none.
fn asked(question: &str) -> Vec<&'static Source> {
    let mut out: Vec<&'static Source> = Vec::new();
    if EDITED_TEXT.is_match(question) {
        return out;
    }
    for sentence in SENTENCE_END.split(owner_question(question)) {
        if !ASKS.is_match(sentence)
            || QUESTION.is_match(sentence)
            || (STATEMENT.is_match(sentence) && !HANDED.is_match(sentence))
            || (ABILITY.is_match(sentence) && !SPECIFIC.is_match(sentence))
            || CARRIED.is_match(sentence)
        {
            continue;
        }
        let sentence = NOT_THE_SOURCE.replace_all(sentence, "");
        let mut named: Vec<&'static Source> = SOURCES
            .iter()
            .filter(|s| s.named.is_match(&sentence))
            .collect();
        if named.is_empty() && DOCUMENT.named.is_match(&sentence) {
            named.push(&DOCUMENT);
        }
        for source in named {
            if !out.iter().any(|s| s.label == source.label) {
                out.push(source);
            }
        }
    }
    out
}

/// Whether `call` reads or changes `source`.
fn serves(source: &Source, call: &ToolCallRecord) -> bool {
    let name = call.name.to_lowercase();
    is_tool_of(&source.label.to_lowercase(), &name) || source.tools.iter().any(|t| name.contains(t))
}

/// The line for `source` over `calls`; `None` when a call to it succeeded.
///
/// What: "ran" would be false after a call that ran and failed, so that turn
/// says that no lookup succeeded.
fn line(source: &Source, calls: &[ToolCallRecord]) -> Option<String> {
    let mut failed = false;
    for call in calls.iter().filter(|c| serves(source, c)) {
        if call.ok {
            return None;
        }
        failed = true;
    }
    let outcome = if failed { "succeeded" } else { "ran" };
    Some(format!(
        "No {} lookup {outcome} in this turn.",
        source.label
    ))
}

/// Whether `answer` already says that no call to `source` succeeded: a claim
/// guard's line, or `line` itself copied by the model from an earlier turn.
fn said(answer: &str, source: &Source, line: &str) -> bool {
    answer.contains(line)
        || answer.contains(NO_TOOL_RESULT)
        || (source.label == "Slack" && answer.contains(NO_SLACK_CALL))
}

/// The start of the owner-request form, which the chat reads only when it
/// ends the reply.
static FORM: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^```ta-request"));

/// `answer` with `note` after its last paragraph, before an owner-request
/// form or a closing thread-name line.
fn placed(answer: &str, note: &str) -> String {
    let Some(form) = FORM.find(answer) else {
        return with_note(answer, note);
    };
    let (text, form) = answer.split_at(form.start());
    match text.trim_end() {
        "" => format!("{note}\n\n{form}"),
        text => format!("{text}\n\n{note}\n\n{form}"),
    }
}

/// `answer`, with one line for each source `question` asks for an act on that
/// no successful call of `calls` served.
///
/// Why: #13309 — the owner takes "yes" as the outcome of an act, and a later
/// turn reads it back as a fact.
/// What: see the module docs. The lines go where [`placed`] puts them; every
/// other answer is returned as it is. With a file sent (`file`), a request for
/// a document may mean that file (#14330), so it gets no line.
/// Test: `super::tests::source_calls_tests::a_source_request_with_no_call_gets_the_line`,
/// `super::tests::source_calls_tests::a_request_that_asks_for_no_act_gets_no_line`,
/// `super::tests::source_calls_tests::only_a_successful_call_to_the_named_source_counts`,
/// `super::tests::source_calls_tests::the_line_goes_before_an_owner_request_form`,
/// `super::tests::source_calls_tests::an_answer_that_says_so_gets_no_second_line`.
pub(super) fn noted<'a>(
    answer: &'a str,
    question: &str,
    calls: &[ToolCallRecord],
    file: bool,
) -> Cow<'a, str> {
    let lines: Vec<String> = asked(question)
        .into_iter()
        .filter(|s| !(file && s.label == DOCUMENT_LABEL))
        .filter_map(|s| line(s, calls).filter(|l| !said(answer, s, l)))
        .collect();
    if lines.is_empty() {
        return Cow::Borrowed(answer);
    }
    tracing::warn!("ask: a source request had no successful call; line added");
    Cow::Owned(placed(answer, &lines.join(" ")))
}

impl AskEngine {
    /// [`noted`] over this engine's settled `answer`.
    ///
    /// Why: #13309 — an event's or a finished handoff's text is data, not a
    /// request, and a brief's or a digest's reader parses the reply.
    /// What: those answers are returned as they are.
    /// Test: `super::tests::source_calls_tests::event_text_is_no_request`,
    /// `super::tests::source_calls_tests::a_thread_ask_stores_the_line`,
    /// `super::tests::source_calls_tests::an_unbacked_yes_is_returned_logged_and_replayed_with_the_line`.
    pub(super) fn source_noted(&self, answer: String, question: &str, turn: &Turn) -> String {
        let data = matches!(
            self.origin,
            Some(AskOrigin::Event | AskOrigin::HandoffFinished)
        ) || self
            .thread
            .as_ref()
            .is_some_and(|t| t.origin == Origin::Event);
        if data || self.kind != AskKind::Ask {
            return answer;
        }
        noted(&answer, question, &turn.calls, turn.file.is_some()).into_owned()
    }
}
