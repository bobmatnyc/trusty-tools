//! Save claims against the turn's write calls (#13178, option B).
//!
//! Why: an ask answered "Stored!" and "I've noted that ..." with no
//! `memory_remember` in the turn, so the owner believed a fact was saved
//! that was not. The prompt also said the tools were read-only apart from
//! `send_email` and `save_markdown`, though the turn held the memory writes;
//! that static line is gone, so the tools that write are named only here.
//! What: [`write_tools_line`] names the turn's write tools, read from the
//! registry the model is given and classed by [`is_write_class`], and says a
//! save claim needs one of them to succeed. [`qualified`] qualifies an answer
//! whose own words claim a store, update or correction ([`MEMORY_CLAIM`])
//! with no successful `memory_remember` (issue criterion 1), or a save
//! ([`SAVE_CLAIM`]) with no successful [`SAVE_TOOLS`] call: it appends
//! [`NOT_SAVED`], or [`NOT_REMEMBERED`] when another write succeeded. An
//! absent call record is an empty one, so the claim fails closed. It reads
//! the owner's request too ([`MEMORY_REQUEST`], [`SAVE_REQUEST`]): "Remember
//! X" with no backing write gets the same line, whatever the reply says.
//! #13309: a sentence stating a Slack result or failure ([`SLACK_RESULT`])
//! with no successful `slack-mcp` call gets [`NO_SLACK_CALL`]; a search count
//! with no successful `slack_search_messages` gets [`NO_SLACK_SEARCH`].
//! Test: `super::tests::store_claims_tests` — the whole module.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use trusty_code::mcp::composed_name;
use trusty_code::tools::ToolRegistry;

use super::SAVE_MARKDOWN_TOOL_NAME;
use super::about_me::is_write_class;
use super::live_state::{ToolCallRecord, fenced};
use super::memory_write::MEMORY_REMEMBER_TOOL_NAME;
use super::save_markdown::NO_FILE_SAVED;
use super::slack_read::{SEARCH_MESSAGES, SLACK_SERVER};

/// The start of the system-message line naming the turn's write tools.
pub(crate) const WRITE_LINE_PREFIX: &str = "Write tools in this turn: ";

/// The line appended to an answer whose save claim no write call backs.
pub const NOT_SAVED: &str = "Not saved: no save tool ran successfully in this turn, so nothing \
     in this reply was saved or stored.";

/// The line a store claim gets when a write other than `memory_remember`
/// succeeded in the turn.
pub const NOT_REMEMBERED: &str = "Not stored: `memory_remember` did not run successfully in this \
     turn, so no fact in this reply was remembered.";

/// The line appended to an answer stating a Slack result no Slack call backs
/// (#13309).
pub const NO_SLACK_CALL: &str =
    "No Slack tool ran successfully in this turn; nothing in this reply came from Slack.";

/// The line appended to an answer stating a Slack search count when other
/// Slack calls succeeded but no `slack_search_messages` call did (#13309).
pub const NO_SLACK_SEARCH: &str = "No Slack message search ran successfully in this turn; no \
     search result in this reply came from Slack.";

/// A search result: a count of messages or results, "returned 5 messages",
/// "found no Slack messages" or "no matching results" (#13309).
static SLACK_SEARCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:no|zero|\d+)\s+(?:matching\s+)?(?:slack\s+)?(?:messages?|results?)\b")
        .expect("static regex")
});

/// A sentence naming Slack: the word, a `slack_*` tool or variable name, or
/// the composed `mcp__slack-mcp__slack_*` tool name; "slacking" is not one.
// #13309: `_` is a word character, so `\b` alone missed `mcp__slack-mcp__…`.
static SLACK_NAMED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:\b|_)slack(?:_\w+)?\b").expect("static regex"));

/// The words that make a Slack sentence state a result or a failure (#13309):
/// "returned", "found <count>", "no messages|results", "failed", "not
/// configured", "unavailable" or a `SLACK_USER_TOKEN` / `SLACK_BOT_TOKEN`.
/// "I can search Slack" or "Slack was not part of it" states neither.
static SLACK_RESULT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:returned|found\s+(?:no|zero|\d+)|no\s+(?:matching\s+)?(?:messages|results)",
        r"|fail(?:ed|s|ure)|not\s+configured|isn['’]t\s+configured|unavailable",
        r"|slack_(?:user|bot)_token)\b",
    ))
    .expect("static regex")
});

/// A claim, in the assistant's own words, that this turn stored a fact: only
/// a successful `memory_remember` backs it (issue criterion 1).
///
/// What: first-person singular "I've/I have stored|noted|remembered|recorded",
/// "I stored", "I'll/I will remember", "it's/that's/this is now|safely
/// stored", "it/that has been stored", "stored|noted (it|that) for later", a
/// bare "Stored!", "Updated!", "Corrected." or "Noted!" sentence (a bare
/// "Noted." is an acknowledgement, not a claim), and
/// "saved|stored|added|updated|corrected|recorded|noted ... (in|to|into)
/// (your|my|the) memory|palace" in one sentence. #13178 criterion 1 (update
/// and correction): "I've updated|corrected" followed by it, that, this,
/// your, my or "the fact|record|entry|detail|name|date|number|value", "I've
/// made a note", "I'll note (that|it|this|down)" and "I'll keep (that|it|
/// this) in mind". A negation ("I have not stored"), "already" (a claim
/// about an earlier turn), "we" (prose about other people: "We saved them a
/// seat.") and a past tense without "have" ("I updated the slides") do not
/// match.
static MEMORY_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?im)\bI(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?",
        r"(?:stored|noted|remembered|recorded)\b",
        r"|\bI\s+(?:(?:just|also)\s+)?stored\b",
        r"|\bI(?:['’]ll|\s+will)\s+(?:(?:now|also|always)\s+)?remember\b",
        r"|\b(?:it|that|this)(?:['’]s|\s+is)\s+(?:now|safely)\s+stored\b",
        r"|\b(?:it|that)\s+has\s+been\s+stored\b",
        r"|\b(?:stored|noted)\s+(?:(?:it|that)\s+)?for\s+later\b",
        // #13178: a bare "Noted." acknowledges a message; only "Noted!" claims a note.
        r"|(?:^|[.!?]\s+)(?:(?:stored|updated|corrected)\s*[!.]|noted\s*!)",
        // #13178 criterion 1: an update or correction of the owner's facts.
        r"|\bI(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?(?:updated|corrected)\s+",
        r"(?:it|that|this|your|my|the\s+(?:fact|record|entry|detail|name|date|number|value))\b",
        r"|\bI(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?made\s+a\s+note\b",
        r"|\bI(?:['’]ll|\s+will)\s+(?:(?:now|also)\s+)?note\s+(?:that|it|this|down)\b",
        r"|\bI(?:['’]ll|\s+will)\s+(?:(?:now|also|always)\s+)?keep\s+(?:that|it|this)\s+in\s+mind\b",
        r"|\b(?:saved|stored|added|updated|corrected|recorded|noted)\b[^.!?\n]{0,60}?",
        r"\b(?:in|to|into)\s+(?:your|my|the)\s+(?:memory|palace|memory\s+palace)\b",
    ))
    .expect("static regex")
});

/// A claim that this turn saved something, a file included: a successful
/// [`SAVE_TOOLS`] call backs it (a calendar, task or forget call does not). The same shapes as [`MEMORY_CLAIM`] with
/// "saved": "I've saved", "I saved", "it's now saved", "it has been saved",
/// "saved (it|that) for later" and a bare "Saved!" sentence.
static SAVE_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?im)\bI(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?saved\b",
        r"|\bI\s+(?:(?:just|also)\s+)?saved\b",
        r"|\b(?:it|that|this)(?:['’]s|\s+is)\s+(?:now|safely)\s+saved\b",
        r"|\b(?:it|that)\s+has\s+been\s+saved\b",
        r"|\bsaved\s+(?:(?:it|that)\s+)?for\s+later\b",
        r"|(?:^|[.!?]\s+)saved\s*[!.]",
    ))
    .expect("static regex")
});

/// An owner sentence asking to remember, note, store or record a fact, or
/// correcting a fact about the owner or the assistant ("Correction: my name
/// is Ann, not Bea."): only a successful `memory_remember` backs it (#13178
/// part B).
///
/// What: anchored at the sentence start, after an optional "please", "also",
/// "and", "now", "ok" or "okay". "Remember" needs "that", "this", "it",
/// "my", "our", "the" or a colon after it, so "Remember to ..." and
/// "Remember what ..." are task instructions; "note" needs "that", "down",
/// "this", "it" or a colon, so "Note the date ..." is one too. "Store" and
/// "record" need "this", "that", "it", "my" or "the", so "Store hours" asks
/// for nothing. A "Correction:" or "Update:" counts only when the whole
/// sentence is one fact, "my|your <thing> is|are|was <value>", with an
/// optional ", not <old value>": "Correction: I meant ..." and "Update: my
/// draft is attached, revise section 2." correct the task's input and ask
/// for no write. [`asks_to`] skips a sentence ending in "?", so "Do you
/// remember ...?" asks for no write.
static MEMORY_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:(?:please|also|and|now|ok|okay)\b,?\s+)*",
        // #13178 final round: a fact to keep, not a task instruction.
        r"(?:remember(?:\s*:|\s+(?:that|this|it|my|our|the)\b)",
        r"|note(?:\s*:|\s+(?:that|down|this|it)\b)|make\s+a\s+note\b",
        r"|(?:store|record)\s+(?:this|that|it|my|the)\b",
        // #13178 final round: the sentence is one personal fact, nothing more.
        r"|(?:correction|update)\s*[:—–-]\s*(?:actually,?\s+)?(?:my|your)\s+",
        r"(?:[\w'’-]+\s+){1,3}(?:is|are|was)\s+[^,.!]+(?:,\s*not\s+[^,.!]+)?[.!]?$)",
    ))
    .expect("static regex")
});

/// An owner sentence asking to save something: a successful [`SAVE_TOOLS`]
/// call backs it, a saved file included. "Save me time" asks for nothing.
static SAVE_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:(?:please|also|and|now|ok|okay)\b,?\s+)*save\s+(?:this|that|it)\b")
        .expect("static regex")
});

/// The line an `answer` stating a Slack result that `calls` does not back
/// gets, if any.
///
/// What: a sentence is a Slack claim when it states a result ([`SLACK_RESULT`])
/// or a count ([`SLACK_SEARCH`]) and names Slack ([`SLACK_NAMED`]), or states
/// a count and `question` names Slack. Result and count words are read in
/// `own` (the answer's own words); the Slack name is read with only quotes
/// blanked, so inline code may name it. With no successful `slack-mcp` call a
/// claim gets [`NO_SLACK_CALL`]; with one but no successful
/// `slack_search_messages`, a count gets [`NO_SLACK_SEARCH`].
/// Test: `super::tests::store_claims_tests::a_slack_result_with_no_slack_call_gets_the_no_slack_line`,
/// `super::tests::store_claims_tests::a_slack_mention_with_no_result_claim_is_unchanged`,
/// `super::tests::store_claims_tests::a_slack_result_after_a_successful_slack_call_is_unchanged`,
/// `super::tests::store_claims_tests::a_slack_name_in_inline_code_still_names_a_slack_result`,
/// `super::tests::store_claims_tests::a_message_count_in_a_slack_turn_gets_the_no_slack_line`,
/// `super::tests::store_claims_tests::a_slack_search_count_needs_a_successful_slack_search`.
fn unbacked_slack_result(
    answer: &str,
    own: &str,
    question: &str,
    calls: &[ToolCallRecord],
) -> Option<&'static str> {
    let prefix = composed_name(SLACK_SERVER, "");
    let search = composed_name(SLACK_SERVER, SEARCH_MESSAGES);
    if calls.iter().any(|c| c.ok && c.name == search) {
        return None;
    }
    let slack_ok = calls.iter().any(|c| c.ok && c.name.starts_with(&prefix));
    // #13309: inline code may name Slack; result words stay read outside it.
    let named = blanked(answer, &QUOTES);
    let slack_turn = SLACK_NAMED.is_match(question);
    let mut claims = sentences(own).filter_map(|range| {
        let (words, names) = (own.get(range.clone())?, named.get(range)?);
        let count = SLACK_SEARCH.is_match(words);
        let result = SLACK_RESULT.is_match(words) || count;
        // #13309: a count in a turn that asked about Slack is a Slack count.
        ((result && SLACK_NAMED.is_match(names)) || (count && slack_turn)).then_some(count)
    });
    if slack_ok {
        // #13309: only a successful search backs a search count.
        claims.any(|count| count).then_some(NO_SLACK_SEARCH)
    } else {
        claims.next().map(|_| NO_SLACK_CALL)
    }
}

/// The byte ranges of `text`'s sentences, split at `.`, `!`, `?` and
/// newlines; a range past a closing delimiter is empty-reversed and skipped
/// by `str::get`.
fn sentences(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut start = 0;
    text.match_indices(['.', '!', '?', '\n'])
        .map(|(i, _)| i)
        .chain([text.len()])
        .map(move |end| {
            let range = start..end;
            start = end + 1;
            range
        })
}

/// Whether a sentence of `question` that is no question matches `request`.
/// Test: `super::tests::store_claims_tests::an_ordinary_question_is_not_flagged`.
fn asks_to(request: &Regex, question: &str) -> bool {
    question
        .split_inclusive(['.', '!', '?', '\n'])
        .map(str::trim)
        .any(|s| !s.ends_with('?') && request.is_match(s))
}

/// The tools whose success backs a plain save claim (#13178 review).
const SAVE_TOOLS: &[&str] = &[SAVE_MARKDOWN_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME];

/// Inline code and quoted text: not the assistant's own words.
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"`[^`\n]*`|"[^"\n]*"|“[^”\n]*”"#).expect("static regex"));

/// Quoted text alone: where inline code may still name a tool (#13309).
static QUOTES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""[^"\n]*"|“[^”\n]*”"#).expect("static regex"));

/// The system-message line naming the write tools `registry` holds.
///
/// Why: #13178 part 1 — the prompt must name exactly the tools that save, so
/// the model neither claims a save no tool made nor denies one it can make.
/// What: every tool name in `registry`'s schemas that [`is_write_class`]
/// classes as a write, sorted, after [`WRITE_LINE_PREFIX`]; then the rule
/// that a save claim needs one of them to succeed in this turn. No write
/// tool gives `none.` and the rule never to claim a save. One line, no
/// trailing newline.
/// Test: `super::tests::store_claims_tests::the_prompt_names_the_turns_write_tools_from_its_registry`.
pub(crate) fn write_tools_line(registry: &ToolRegistry) -> String {
    let mut names: Vec<String> = registry
        .schemas()
        .iter()
        .filter_map(|s| s["function"]["name"].as_str())
        .filter(|name| is_write_class(name))
        .map(|name| format!("`{name}`"))
        .collect();
    names.sort();
    names.dedup();
    // #13178 criterion 1: a store claim needs the memory write itself.
    let memory = if names.contains(&format!("`{MEMORY_REMEMBER_TOOL_NAME}`")) {
        format!(
            " To say you stored, remembered or noted a fact, `{MEMORY_REMEMBER_TOOL_NAME}` must \
             have returned success in this turn."
        )
    } else {
        String::new()
    };
    if names.is_empty() {
        return format!(
            "{WRITE_LINE_PREFIX}none. Never say you saved, stored, remembered or noted \
             something; say plainly it was not saved."
        );
    }
    format!(
        "{WRITE_LINE_PREFIX}{}. Only these save or change anything; every other tool only \
         reads. Say you saved, stored, remembered or noted something only after one of them \
         returned success in this turn; otherwise say plainly it was not saved.{memory}",
        names.join(", ")
    )
}

/// `text` with fenced code, inline code and quotes blanked: the assistant's
/// own words, at their original offsets.
/// Test: `super::tests::store_claims_tests::ordinary_uses_of_the_words_are_unchanged`.
fn own_words(text: &str) -> String {
    blanked(text, &QUOTED)
}

/// `text` with fenced code and every `spans` match blanked, at their
/// original offsets.
fn blanked(text: &str, spans: &Regex) -> String {
    let mut own = text.to_string();
    // #13178: blank what is not the assistant's own words, keeping offsets.
    for range in fenced(text)
        .into_iter()
        .chain(spans.find_iter(text).map(|m| m.range()))
    {
        own.replace_range(range.clone(), &" ".repeat(range.len()));
    }
    own
}

/// [`checked_for`] with no owner request, for the tests that check a bare
/// answer.
#[cfg(test)] // #13178: the asks call `qualified` with the request.
pub(crate) fn checked<'a>(answer: &'a str, calls: &[ToolCallRecord]) -> Cow<'a, str> {
    checked_for(answer, "", calls)
}

/// [`qualified`]'s answer alone, for the tests that check the text.
#[cfg(test)] // #13309: the asks call `qualified`, which also reports the Slack line.
pub(crate) fn checked_for<'a>(
    answer: &'a str,
    question: &str,
    calls: &[ToolCallRecord],
) -> Cow<'a, str> {
    qualified(answer, question, calls).0
}

/// `answer`, with [`NOT_SAVED`] or [`NOT_REMEMBERED`] appended when it
/// claims a save, or `question` asks for one, that `calls` does not back.
///
/// Why: #13178 part 2 — prompt wording does not bind a model, so the owner
/// must never see an unqualified save claim from a turn that saved nothing.
/// What: a [`MEMORY_CLAIM`] with no successful `memory_remember` gets
/// [`NOT_SAVED`] when no [`is_write_class`] call succeeded, else
/// [`NOT_REMEMBERED`] (#13178 criterion 1: a saved file is no stored fact).
/// A [`SAVE_CLAIM`] with no successful [`SAVE_TOOLS`] call gets
/// [`NOT_SAVED`]. Otherwise, or when
/// the answer already ends in either line, it is unchanged (borrowed). The
/// model's text may hold the requested answer, so it is qualified, not cut;
/// the line follows on its own paragraph, before a closing thread-name line
/// (#13237). An empty `calls` (no record)
/// counts as nothing saved.
/// #13178 part B: a model that writes nothing can answer "Remember X" with
/// "Noted." or "Done — ... is saved.", words no reply pattern can hold. So,
/// with no claim found, a [`MEMORY_REQUEST`] in `question` with no
/// successful `memory_remember` gets [`NOT_SAVED`], or [`NOT_REMEMBERED`]
/// when another write succeeded, and a [`SAVE_REQUEST`] with no successful
/// [`SAVE_TOOLS`] call gets [`NOT_SAVED`]. An answer that already ends in
/// `save_markdown`'s no-file notice gets no second line.
/// #13309: an answer stating a Slack result or failure with no successful
/// `slack-mcp` call ([`unbacked_slack_result`]) gets [`NO_SLACK_CALL`], and
/// a search count with only other Slack calls succeeding gets
/// [`NO_SLACK_SEARCH`], first, once, so a save line still ends the answer.
/// Test: `super::tests::store_claims_tests::a_slack_result_with_no_slack_call_gets_the_no_slack_line`,
/// `super::tests::store_claims_tests::both_asks_qualify_a_slack_result_with_no_slack_call`,
/// `super::tests::store_claims_tests::a_slack_mention_with_no_result_claim_is_unchanged`,
/// `super::tests::store_claims_tests::a_slack_result_after_a_successful_slack_call_is_unchanged`,
/// `super::tests::store_claims_tests::a_real_or_zero_slack_result_after_a_lone_successful_call_is_unchanged`,
/// `super::tests::store_claims_tests::an_unavailable_slack_tool_with_no_call_gets_the_no_slack_line`,
/// `super::tests::store_claims_tests::a_slack_refusal_with_no_call_is_unchanged`,
/// `super::tests::store_claims_tests::a_slack_name_in_inline_code_still_names_a_slack_result`,
/// `super::tests::store_claims_tests::a_message_count_in_a_slack_turn_gets_the_no_slack_line`,
/// `super::tests::store_claims_tests::a_slack_search_count_needs_a_successful_slack_search`,
/// `super::tests::store_claims_tests::a_save_claim_with_no_write_call_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_save_claim_after_a_failed_write_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_save_claim_after_a_successful_memory_write_is_unchanged`,
/// `super::tests::store_claims_tests::ordinary_uses_of_the_words_are_unchanged`,
/// `super::tests::store_claims_tests::a_memory_claim_beside_only_a_file_save_gets_the_not_stored_line`,
/// `super::tests::store_claims_tests::update_and_correction_claims_with_no_write_get_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_save_claim_beside_only_a_calendar_or_forget_write_is_not_backed`,
/// `super::tests::store_claims_tests::no_call_record_fails_closed`,
/// `super::tests::store_claims_tests::a_bare_noted_acknowledgement_is_unchanged`,
/// `super::tests::store_claims_tests::a_remember_request_answered_done_with_no_write_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_remember_request_answered_already_stored_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_remember_or_correction_request_answered_noted_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::an_ordinary_question_is_not_flagged`,
/// `super::tests::store_claims_tests::a_remember_request_after_a_successful_memory_write_is_unchanged`,
/// `super::tests::store_claims_tests::a_save_request_is_backed_by_a_file_save_but_a_remember_request_is_not`,
/// `super::tests::store_claims_tests::a_thread_turn_reads_the_request_too`,
/// `super::tests::store_claims_tests::a_task_instruction_or_task_input_correction_is_not_flagged`,
/// The second value is true when the guard added [`NO_SLACK_CALL`] or
/// [`NO_SLACK_SEARCH`]: #13309 — a plain-ask turn the guard gave its
/// no-Slack line stays out of the turn log, read from the guard's own
/// decision, never from the text.
/// Test: `super::tests::store_claims_tests::the_not_saved_line_goes_before_a_closing_thread_name_line`,
/// `super::tests::turn_left_out_tests::a_failed_call_or_a_slack_qualified_answer_is_not_logged`.
pub(crate) fn qualified<'a>(
    answer: &'a str,
    question: &str,
    calls: &[ToolCallRecord],
) -> (Cow<'a, str>, bool) {
    // #13237: the checks and the line go before a closing thread-name line.
    let (kept, _) = super::writing::split_name(answer);
    if kept.ends_with(NOT_SAVED) || kept.ends_with(NOT_REMEMBERED) {
        return (Cow::Borrowed(answer), false);
    }
    let own = own_words(answer);
    let succeeded = |names: &[&str]| {
        calls
            .iter()
            .any(|c| c.ok && names.contains(&c.name.as_str()))
    };
    let wrote = calls.iter().any(|c| c.ok && is_write_class(&c.name));
    // #13178 criterion 1: only a successful `memory_remember` backs a store.
    let line = if MEMORY_CLAIM.is_match(&own) && !succeeded(&[MEMORY_REMEMBER_TOOL_NAME]) {
        Some(if wrote { NOT_REMEMBERED } else { NOT_SAVED })
    } else if SAVE_CLAIM.is_match(&own) && !succeeded(SAVE_TOOLS) {
        // #13178 review: a calendar, task or forget write is no save.
        Some(NOT_SAVED)
    } else if asks_to(&MEMORY_REQUEST, question) && !succeeded(&[MEMORY_REMEMBER_TOOL_NAME]) {
        // #13178 part B: the owner asked for a memory write and none ran.
        Some(if wrote { NOT_REMEMBERED } else { NOT_SAVED })
    } else if asks_to(&SAVE_REQUEST, question)
        && !succeeded(SAVE_TOOLS)
        && !kept.ends_with(NO_FILE_SAVED)
    {
        // #13178 part B: a requested save; a failed file save already says so.
        Some(NOT_SAVED)
    } else {
        None
    };
    // #13309: a Slack result or failure needs a successful slack-mcp call,
    // and a search count a successful search.
    let slack = if kept.contains(NO_SLACK_CALL) || kept.contains(NO_SLACK_SEARCH) {
        None
    } else {
        unbacked_slack_result(answer, &own, question, calls)
    };
    if line.is_none() && slack.is_none() {
        return (Cow::Borrowed(answer), false);
    }
    let mut out = answer.to_string();
    for note in [slack, line].into_iter().flatten() {
        super::writing::append_note(&mut out, note);
    }
    (Cow::Owned(out), slack.is_some())
}
