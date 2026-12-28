//! Source lookup: a request built on a named document searches the OKG
//! before the model answers, and an answer with no source behind it says so
//! (#12841).
//!
//! Why: asked "Use the Birch meeting brief. Prepare an all-hands outline …",
//! a local model made no tool call and returned a generic outline without the
//! brief's goal or rehearsal (UAT: `tool calls=0`). A prompt does not make a
//! local model search, so the engine searches itself.
//! What:
//! - The trigger ([`named_source`]): the question names a document, meeting
//!   or source as `the|my|our|this|that`, then one to three capitalised name
//!   words, then one or two document nouns ([`DOC_NOUNS`]): "the Birch
//!   meeting brief", "my Q3 Planning notes". The query is the name and nouns.
//!   A reference after `about`, `on`, `regarding`, `re`, `for` or
//!   `concerning` is a topic, not a source, and one named only by a time
//!   word ([`TIME_WORDS`]: "this Monday meeting") is no source; neither
//!   triggers. A question
//!   without such a reference gets no lookup.
//! - [`read`]: on a trigger the engine calls `okg_search` through the logged
//!   registry, so the call is in the tool-call log, and puts the call and its
//!   result in the transcript after the question, before the model. When an
//!   `okg_search` already ran this turn (the #12832 title read), its record
//!   is classified instead, failed or not; no second search runs.
//! - [`settle`]: a lookup that found the source (a hit line holding a name
//!   word) leaves the answer alone: the source reached the model before it
//!   answered (#12841 option (b)). After a lookup that found nothing or
//!   failed, a build-from-source request ([`BUILD`]: use, prepare, outline,
//!   create, draft, summarise … as the imperative) with no other successful
//!   tool call and no `save_markdown` call this turn gets [`not_found_reply`]
//!   in place of its answer; any other ask keeps its answer with
//!   [`not_found_note`] appended. A refused save counts (#13345): its reply
//!   names the outcome and the existing path.
//! - [`builds_or_revises`]: [`BUILD`] or a revise verb; the writing flow's
//!   by-title reply skips such a request (#12832 item 11). [`builds_title`]
//!   is the narrower test for a request that opens with the verb (#14319).
//!
//! Test: `super::tests::source_lookup_tests` — the whole module.

use std::borrow::Cow;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::json;
use trusty_code::agent_loop::Transcript;
use trusty_code::llm::{FunctionCall, ToolCall};
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::live_state::ToolCallRecord;
use super::okg_docs;
use super::okg_search::OKG_SEARCH_TOOL_NAME;
use super::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME;
use super::save_markdown::SAVE_MARKDOWN_TOOL_NAME;
use super::source_tools::reads_nothing;

/// The tool call id the source lookup carries in the transcript.
const LOOKUP_CALL_ID: &str = "engine-read-source";

/// Nouns that name a document, meeting or source.
pub const DOC_NOUNS: &[&str] = &[
    "agenda",
    "brief",
    "doc",
    "document",
    "draft",
    "meeting",
    "memo",
    "minutes",
    "note",
    "notes",
    "plan",
    "report",
    "source",
    "spec",
    "summary",
    "transcript",
];

/// A determiner, one to three capitalised name words (1), then one or two
/// lowercase words (2), the last of which must be a [`DOC_NOUNS`] entry.
static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:[Tt]he|[Mm]y|[Oo]ur|[Tt]his|[Tt]hat)\s+((?:[A-Z][\w'-]*\s+){1,3})([a-z]+(?:\s+[a-z]+)?)\b",
    )
    .expect("static regex")
});

/// A word before a reference that makes it a topic, not a source.
const TOPIC_WORDS: &[&str] = &["about", "on", "regarding", "re", "for", "concerning"];

/// Name words that make a time, not a source: "this Monday meeting".
const TIME_WORDS: &[&str] = &[
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "today",
    "tomorrow",
    "yesterday",
    "morning",
    "weekly",
    "daily",
    "monthly",
    "next",
    "last",
];

/// A request to build something from a source: a build verb as the
/// imperative (at a sentence start, or after `please`, `you`, `and`,
/// `then`), or "based on". "Open my draft …" is no build request: `draft`
/// there is a noun; nor is "… ready to use?".
static BUILD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[.!?;:\n]\s*|\b(?:please|you|and|then)\s+)(?:use|prepare|outline|create|draft|make|build|write|turn|summari[sz]e)\b|\bbased\s+on\b",
    )
    .expect("static regex")
});

/// #12832 item 11: a revise verb in the same imperative position as
/// [`BUILD`]. Kept apart from [`BUILD`] so [`settle`] is unchanged.
static REVISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[.!?;:\n]\s*|\b(?:please|you|and|then)\s+)(?:revise|rewrite|redraft|rework|edit|shorten|lengthen|expand|tighten|trim|cut|condense|simplify|polish|proofread|rephrase|reword|improve|update|fix|change|continue|finish)\b",
    )
    .expect("static regex")
});

/// Whether `question` asks to build something ([`BUILD`]) or to revise
/// something ([`REVISE`]); either makes it no lookup request.
///
/// Why: #12832 item 11 (Architect ruling) — the by-title reply answers a
/// lookup only; a revise or writing request keeps the model's answer.
/// What: [`BUILD`] or [`REVISE`] matches `question`. [`settle`] still tests
/// [`BUILD`] alone.
/// Test: `super::tests::writing_tests::a_revise_request_by_title_keeps_the_model_revision`,
/// `super::tests::writing_tests::a_rewrite_request_for_a_missing_title_keeps_the_model_text`.
pub fn builds_or_revises(question: &str) -> bool {
    BUILD.is_match(question) || REVISE.is_match(question)
}

/// Whether `question` opens with a verb of [`BUILD`] or [`REVISE`] and names
/// `title` after it in the same sentence.
///
/// Why: #14319 — [`builds_or_revises`] also takes "Did you update …?" and a
/// verb in a quoted mail; a tied title there must not stop the request.
/// What: the verb is the first word of [`okg_docs::request_of`]; `you finish`,
/// `then make` and `based on` are no opening verb.
/// Test: `super::tests::writing_unit_tests::only_an_opening_verb_builds_a_title`.
pub fn builds_title(question: &str, title: &str) -> bool {
    let request = okg_docs::request_of(question);
    [&*BUILD, &*REVISE]
        .into_iter()
        .filter_map(|verbs| verbs.find(request))
        .filter(|verb| verb.start() == 0 && !verb.as_str().contains(char::is_whitespace))
        .any(|verb| {
            let rest = okg_docs::sentence_of(&request[verb.end()..], title);
            let words = |s: &str| format!(" {} ", okg_docs::normalize(s));
            words(rest).contains(&words(title))
        })
}

/// One `okg_search` hit line: `path:line: text`; group 1 is the text.
static HIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\S+:\d+: (.+)$").expect("static regex"));

/// What the engine's source lookup did this turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// The question names no document, or an `okg_search` already ran.
    None,
    /// The search returned hit lines holding a name word.
    Found {
        /// The query searched.
        query: String,
        /// The hit lines' text.
        hits: Vec<String>,
        /// The name words, lowercase.
        names: Vec<String>,
    },
    /// The search returned nothing for the named source.
    NotFound {
        /// The query searched.
        query: String,
    },
    /// The search failed or timed out.
    Failed {
        /// The query searched.
        query: String,
        /// Why, for the reply.
        error: String,
    },
}

/// The query and name words of the document `question` names, or `None`.
///
/// What: the first [`REFERENCE`] whose lowercase words end in a
/// [`DOC_NOUNS`] noun, or whose first lowercase word is one, the word after
/// it dropped ("the Birch meeting brief" → `Birch meeting brief`; "the Birch
/// meeting tomorrow" → `Birch meeting`).
/// Test: `super::tests::source_lookup_tests::the_trigger_is_a_named_document_reference`.
pub fn named_source(question: &str) -> Option<(String, Vec<String>)> {
    REFERENCE.captures_iter(question).find_map(|c| {
        let before = question[..c.get(0)?.start()].trim_end();
        let last = before.rsplit(|ch: char| !ch.is_alphanumeric()).next()?;
        if TOPIC_WORDS.contains(&last.to_lowercase().as_str()) {
            return None;
        }
        let names: Vec<&str> = c[1].split_whitespace().collect();
        if names
            .iter()
            .all(|n| TIME_WORDS.contains(&n.to_lowercase().as_str()))
        {
            return None;
        }
        let tail: Vec<&str> = c[2].split_whitespace().collect();
        let nouns: Vec<&str> = match tail.as_slice() {
            [.., last] if DOC_NOUNS.contains(last) => tail.clone(),
            [first, _] if DOC_NOUNS.contains(first) => vec![first],
            _ => return None,
        };
        let query = names
            .iter()
            .chain(&nouns)
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        let names = names.iter().map(|n| n.to_lowercase()).collect();
        Some((query, names))
    })
}

/// The engine's source lookup, before the model runs.
///
/// Why: see the module docs; the model then answers with the source in
/// front of it, whatever it would have called.
/// What: when `calls` already holds an `okg_search` (the title read of
/// `titled`, or of the [`named_source`] reference), classifies its record,
/// failed or not. Otherwise, on a [`named_source`] trigger, dispatches
/// `okg_search` through `registry` (the logged one) within `bound`, pushes
/// the call and its result onto `transcript`, and classifies the result.
/// Test: `super::tests::source_lookup_tests::the_birch_prompt_is_looked_up_before_a_model_that_never_searches`,
/// `super::tests::source_lookup_tests::a_turn_that_already_searched_gets_no_second_lookup`,
/// `super::tests::source_lookup_tests::a_failed_title_read_gives_the_not_found_reply`,
/// `super::tests::source_lookup_tests::a_failed_read_of_an_unparsed_title_gives_the_not_found_reply`.
pub async fn read(
    question: &str,
    titled: Option<&str>,
    calls: &[ToolCallRecord],
    registry: &ToolRegistry,
    transcript: &mut Transcript,
    bound: Duration,
) -> Lookup {
    let named = titled.map(title_names).or_else(|| named_source(question));
    let Some((query, names)) = named else {
        return Lookup::None;
    };
    // #12841 review: an earlier search of the turn is classified, never skipped.
    if let Some(done) = calls.iter().rev().find(|c| c.name == OKG_SEARCH_TOOL_NAME) {
        return classify(query, names, &done.text, done.ok);
    }
    let args = json!({ "query": query });
    let dispatch = registry.dispatch(OKG_SEARCH_TOOL_NAME, args.clone());
    let (text, ok) = match tokio::time::timeout(bound, dispatch).await {
        Ok(ToolResult::Success { text, .. }) => (text, true),
        Ok(other) => (other.content().to_string(), false),
        Err(_) => ("the search timed out".to_string(), false),
    };
    let call = ToolCall {
        id: LOOKUP_CALL_ID.into(),
        kind: "function".into(),
        function: FunctionCall {
            name: OKG_SEARCH_TOOL_NAME.into(),
            arguments: args.to_string(),
        },
    };
    transcript.push_assistant(None, std::slice::from_ref(&call));
    transcript.push_tool_result(LOOKUP_CALL_ID, OKG_SEARCH_TOOL_NAME, &text);
    // #13322: the model sees the fenced text; the hit lines are its body.
    let lookup = classify(query, names, super::tool_fence::fenced_body(&text), ok);
    let outcome = match &lookup {
        Lookup::Found { .. } => "found",
        Lookup::NotFound { .. } => "not-found",
        _ => "failed",
    };
    tracing::info!("ask: engine read tool={OKG_SEARCH_TOOL_NAME} result={outcome} (source)");
    lookup
}

/// The [`Lookup`] a search result `text` makes: `Found` when a hit line holds
/// a name word, `Failed` when `ok` is false, else `NotFound`.
/// Test: `super::tests::source_lookup_tests::a_lookup_result_is_classified_by_its_hits`.
pub fn classify(query: String, names: Vec<String>, text: &str, ok: bool) -> Lookup {
    if !ok {
        return Lookup::Failed {
            query,
            error: text.lines().next().unwrap_or_default().to_string(),
        };
    }
    let hits: Vec<String> = HIT
        .captures_iter(text)
        .map(|c| c[1].trim().to_string())
        .collect();
    let named = hits.iter().any(|h| {
        let lower = h.to_lowercase();
        names.iter().any(|n| lower.contains(n.as_str()))
    });
    if named {
        Lookup::Found { query, hits, names }
    } else {
        Lookup::NotFound { query }
    }
}

/// The query and name words of a document `title`: its words that are not
/// [`DOC_NOUNS`], or all its words when every one is ("Meeting Notes").
/// Test: `super::tests::source_lookup_tests::a_title_of_only_document_nouns_is_found`.
fn title_names(title: &str) -> (String, Vec<String>) {
    let words: Vec<String> = title.split_whitespace().map(str::to_lowercase).collect();
    let names: Vec<String> = words
        .iter()
        .filter(|w| !DOC_NOUNS.contains(&w.as_str()))
        .cloned()
        .collect();
    // #12841: a title of only document nouns would match no hit line.
    let names = if names.is_empty() { words } else { names };
    (title.to_string(), names)
}

/// `answer` settled against `lookup`; borrowed when it stands.
///
/// What: see the module docs; an `okg_search` call is not an "other" tool
/// call.
/// Test: `super::tests::source_lookup_tests::the_birch_prompt_is_looked_up_before_a_model_that_never_searches`,
/// `super::tests::source_lookup_tests::a_paraphrase_of_a_found_source_is_kept`,
/// `super::tests::source_lookup_tests::a_failed_or_empty_lookup_never_passes_a_generic_outline`,
/// `super::tests::source_lookup_tests::an_ordinary_ask_keeps_its_answer`,
/// `super::tests::source_lookup_tests::an_ordinary_ask_gets_no_lookup`,
/// `super::tests::source_lookup_tests::a_readiness_question_is_not_a_build_request`,
/// `super::tests::source_lookup_tests::a_refused_save_keeps_its_reply_after_a_failed_or_empty_lookup`,
/// `super::tests::source_lookup_tests::a_build_request_with_no_save_still_gets_the_not_found_reply`.
pub fn settle<'a>(
    answer: &'a str,
    lookup: &Lookup,
    question: &str,
    calls: &[ToolCallRecord],
) -> Cow<'a, str> {
    let build = BUILD.is_match(question)
        && !calls.iter().any(|c| {
            // #13345: a save, made or refused, has an outcome the reply keeps.
            c.name == SAVE_MARKDOWN_TOOL_NAME
                // #12832 (F4): the engine's saved-file read is not the model's work.
                || (c.ok
                    // #13773: a computation is no work from a source.
                    && !reads_nothing(&c.name)
                    && c.name != OKG_SEARCH_TOOL_NAME
                    && c.name != READ_SAVED_MARKDOWN_TOOL_NAME)
        });
    match lookup {
        // #12841 option (b): a found source never replaces the answer.
        Lookup::None | Lookup::Found { .. } => Cow::Borrowed(answer),
        Lookup::NotFound { query } if !build => noted(answer, query, None),
        Lookup::Failed { query, error } if !build => noted(answer, query, Some(error)),
        Lookup::NotFound { query } => {
            tracing::warn!("ask: the source lookup found nothing; answer replaced");
            Cow::Owned(not_found_reply(query, None))
        }
        Lookup::Failed { query, error } => {
            tracing::warn!("ask: the source lookup failed; answer replaced");
            Cow::Owned(not_found_reply(query, Some(error)))
        }
    }
}

/// The reply when the lookup for `query` found nothing, or failed with
/// `error`: nothing is presented as built from the source.
/// Test: `super::tests::source_lookup_tests::a_failed_or_empty_lookup_never_passes_a_generic_outline`.
pub fn not_found_reply(query: &str, error: Option<&str>) -> String {
    let what = match error {
        Some(e) => format!("the search failed ({e})"),
        None => "it found nothing".to_string(),
    };
    format!(
        "I searched my knowledge base for \"{query}\" and {what}, so I have not built anything \
         from that source. Tell me its exact title, or add it to my knowledge base."
    )
}

/// `answer` with [`not_found_note`] appended, before a `thread-name:` line.
fn noted<'a>(answer: &str, query: &str, error: Option<&str>) -> Cow<'a, str> {
    tracing::warn!("ask: the source lookup found nothing; note appended");
    let mut out = answer.to_string();
    super::writing::append_note(&mut out, &not_found_note(query, error));
    Cow::Owned(out)
}

/// The one-line note an ordinary ask gets when its lookup found nothing.
/// Test: `super::tests::source_lookup_tests::an_ordinary_ask_keeps_its_answer`.
pub fn not_found_note(query: &str, error: Option<&str>) -> String {
    let what = error.map_or("found nothing".to_string(), |e| format!("failed ({e})"));
    format!(
        "Note: my knowledge-base search for \"{query}\" {what}; this answer does not come from that source."
    )
}
