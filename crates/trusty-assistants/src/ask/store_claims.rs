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
//! absent call record is an empty one, so the claim fails closed. #13230:
//! the decision reads the reply and the write results, and a
//! `memory_remember` backs a claim only when its result says the fact was
//! stored ([`stored`]). A reply that is only an acknowledgement
//! ([`ACK_ONLY`]) or opens on a bare "Noted" ([`BARE_NOTED`]) gets
//! [`NOT_SAVED`] when no call that is not a read succeeded. The owner's phrasing
//! is read for one reply shape only: "already stored" ([`ALREADY_STORED`])
//! answering a store request ([`store_request`]) with no save.
//! #13309: an answer with a sentence stating a Slack result or failure
//! ([`SLACK_RESULT`]) and no successful `slack-mcp` call is replaced, whole,
//! by [`NO_SLACK_CALL`]. An answer with a search count, after other Slack
//! calls succeeded but no `slack_search_messages` did, keeps its text and gets
//! [`NO_SLACK_SEARCH`] as its last paragraph, before a closing `thread-name:`
//! line ([`super::writing::append_note`]). #13526: with no Slack tool offered
//! ([`slack_offered`]) or called, only an answer sentence naming Slack is a
//! Slack claim. #13309: a match or count no successful read backs, whatever
//! it names, replaces the answer with [`count_claims::NO_TOOL_RESULT`].
//! Test: `super::tests::store_claims_tests` — the whole module.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use trusty_code::mcp::composed_name;
use trusty_code::tools::ToolRegistry;

use super::SAVE_MARKDOWN_TOOL_NAME;
use super::about_me::{is_acting_class, is_write_class};
use super::count_claims;
use super::file_claims::{self, Verdict};
use super::live_state::{FileRead, ToolCallRecord, fenced};
use super::memory_write::MEMORY_REMEMBER_TOOL_NAME;
use super::slack_read::{SEARCH_MESSAGES, SLACK_SERVER};

/// The start of the system-message line naming the turn's write tools.
pub(crate) const WRITE_LINE_PREFIX: &str = "Write tools in this turn: ";

/// The line appended to an answer whose save claim no write call backs.
/// #13439: plain words, no tool name.
pub const NOT_SAVED: &str =
    "Not saved: I didn't actually save or remember anything from this reply.";

/// The line a store claim gets when a write other than `memory_remember`
/// succeeded in the turn.
pub const NOT_REMEMBERED: &str = "Not stored: I didn't actually remember any fact from this reply.";

/// The whole answer in place of one stating a Slack result no Slack call
/// backs (#13309).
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
/// bare "Stored!", "Updated!", "Corrected." or "Noted!" sentence, and
/// "saved|stored|added|updated|corrected|recorded|noted ... (in|to|into)
/// (your|my|the) memory|palace" in one sentence. #13178 criterion 1 (update
/// and correction): "I've updated|corrected" followed by it, that, this,
/// your, my or "the fact|record|entry|detail|name|date|number|value", "I've
/// made a note", "I'll note (that|it|this|down)" and "I'll keep (that|it|
/// this) in mind". #13230: "Remembered:" or "Stored:" opening a sentence or
/// following a dash, "I'll keep <up to four words> in mind", "I won't
/// forget", and a sentence ending "is|are|'s|has been (now|safely)
/// stored|remembered|noted". A negation ("I have not stored"), "already" (a
/// recall of an earlier turn: "it's already stored"), "we" (prose about
/// other people: "We saved them a seat.") and a past tense without "have"
/// ("I updated the slides") do not match. A bare "Noted" is [`BARE_NOTED`];
/// "already" is [`ALREADY_STORED`].
/// Why the reply side may be a list when the owner side could not (#13230):
/// the model is told to use "saved, stored, remembered or noted" only after
/// a write succeeds ([`write_tools_line`]). This list is wider than those
/// four words: a bounded list of the shapes seen and reviewed, not a closed
/// set of every way a reply can claim a save. Whether anything was stored is
/// read from the call record, never from these words.
static MEMORY_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?im)\bI(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?",
        r"(?:stored|noted|remembered|recorded)\b",
        r"|\bI\s+(?:(?:just|also)\s+)?stored\b",
        r"|\bI(?:['’]ll|\s+will)\s+(?:(?:now|also|always)\s+)?remember\b",
        r"|\b(?:it|that|this)(?:['’]s|\s+is)\s+(?:now|safely)\s+stored\b",
        r"|\b(?:it|that)\s+has\s+been\s+stored\b",
        r"|\b(?:stored|noted)\s+(?:(?:it|that)\s+)?for\s+later\b",
        r"|(?:^|[.!?]\s+|\s?[—–]\s*|\s-\s+)(?:(?:stored|updated|corrected)\s*[!.]",
        r"|(?:stored|remembered)\s*(?:[!.:]|$))",
        // #13230: no "already" — "it's already stored" recalls an earlier turn.
        r"|\b(?:is|are|['’]s|has\s+been|have\s+been)\s+(?:(?:now|safely)\s+)?",
        r"(?:stored|remembered|noted)\s*(?:[.!]|$)",
        r"|\bI\s+(?:won['’]t|will\s+not)\s+forget\b",
        // #13178 criterion 1: an update or correction of the owner's facts.
        r"|\bI(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?(?:updated|corrected)\s+",
        r"(?:it|that|this|your|my|the\s+(?:fact|record|entry|detail|name|date|number|value))\b",
        r"|\bI(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?made\s+a\s+note\b",
        r"|\bI(?:['’]ll|\s+will)\s+(?:(?:now|also)\s+)?note\s+(?:that|it|this|down)\b",
        // #13230: "I'll keep your gate code in mind" keeps a fact too.
        r"|\bI(?:['’]ll|\s+will)\s+(?:(?:now|also|always)\s+)?keep\s+(?:[\w'’-]+\s+){1,4}?in\s+mind\b",
        r"|\b(?:saved|stored|added|updated|corrected|recorded|noted)\b[^.!?\n]{0,60}?",
        r"\b(?:in|to|into)\s+(?:your|my|the)\s+(?:memory|palace|memory\s+palace)\b",
    ))
    .expect("static regex")
});

/// A claim that this turn saved something, a file included: a successful
/// [`SAVE_TOOLS`] call backs it (a calendar, task or forget call does not). The same shapes as [`MEMORY_CLAIM`] with
/// "saved": "I've saved", "I saved", "it's now saved", "it has been saved",
/// "saved (it|that) for later" and a bare "Saved!" sentence. #13230: also
/// "saved:" after a dash ("Got it — saved: 4417."), and a sentence ending
/// "is|are|'s|has been (now|safely) saved" ("Sure, it's saved."). A place
/// ("Your invoice is saved in Drive.") or "already" is no claim of this turn.
static SAVE_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?im)\bI(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?saved\b",
        r"|\bI\s+(?:(?:just|also)\s+)?saved\b",
        r"|\b(?:it|that|this)(?:['’]s|\s+is)\s+(?:now|safely)\s+saved\b",
        r"|\b(?:it|that)\s+has\s+been\s+saved\b",
        r"|\bsaved\s+(?:(?:it|that)\s+)?for\s+later\b",
        // #13230: the shapes `MEMORY_CLAIM` reads, with "saved".
        r"|(?:^|[.!?]\s+|\s?[—–]\s*|\s-\s+)saved\s*(?:[!.:]|$)",
        r"|\b(?:is|are|['’]s|has\s+been|have\s+been)\s+(?:(?:now|safely)\s+)?",
        r"saved\s*(?:[.!]|$)",
    ))
    .expect("static regex")
});

/// A reply that is only an acknowledgement (#13230): "Done.", "Got it.",
/// "Will do.", "Okay, I'll remember that.", "Sure thing.", "I've written
/// that down". It claims whatever the owner asked, so with no successful
/// non-read call it gets [`NOT_SAVED`]; after a successful send, write or
/// unlisted MCP call it is unchanged.
/// What: the whole reply (own words, trimmed) is one or more acknowledgements
/// with optional "ok", "okay", "sure", "alright", "great", "perfect" or
/// "thanks" around them; a bare "OK" or "Sure." is no acknowledgement of a
/// task. A bounded, reviewed list, not a closed set.
static ACK_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    let core = concat!(
        r"(?:done|got\s+it|will\s+do|sure\s+thing|understood|noted|all\s+set|on\s+it",
        r"|you\s+got\s+it|consider\s+it\s+done",
        r"|i(?:['’]ll|\s+will)\s+(?:remember|keep\s+(?:that|it|this)\s+in\s+mind)",
        r"(?:\s+(?:that|it|this))?",
        r"|i(?:['’]ve|\s+have)\s+(?:written|jotted|noted|put)\s+(?:that|it|this)\s+down)\b",
    );
    let item = format!(r"(?:{core}|(?:ok(?:ay)?|sure|alright|great|perfect|thanks)\b)");
    let sep = r"[\s,.!;:—–-]*";
    Regex::new(&format!(
        r"(?i)^(?:{item}{sep})*{core}{sep}(?:{item}{sep})*$"
    ))
    .expect("static regex")
});

/// A bare "Noted" opening a sentence or following a dash ("Noted.", "Done —
/// noted:", "Noted for later"). #13230: it backs no claim of a memory write
/// by itself, so it counts only when no non-read call succeeded; "Noted
/// for Friday 3pm." after a calendar create is that write's confirmation.
static BARE_NOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?im)(?:^|[.!?]\s+|\s?[—–]\s*|\s-\s+)",
        r"noted(?:\s*(?:[!.:,—–]|$)|\s+(?:in|for|and|down)\b)",
    ))
    .expect("static regex")
});

/// A reply saying the fact is "already stored|saved|remembered|noted" (#13230).
static ALREADY_STORED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\balready\s+(?:been\s+)?(?:stored|saved|remembered|noted)\b")
        .expect("static regex")
});

/// A store verb in the owner's message: remember, keep, save, note, store,
/// or "don't forget".
static STORE_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:remember|keep|save|note|store)\b|\b(?:don['’]t|do\s+not)\s+forget\b")
        .expect("static regex")
});

/// A message opening as a question: a wh-word, or "do|does|did|is|are".
static QUESTION_OPENING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:what|which|who|whom|whose|when|where|why|how|do|does|did|is|are)\b")
        .expect("static regex")
});

/// "Can|could|would|will you (please) <store verb>" opening the message.
static ASK_TO_STORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:can|could|would|will)\s+you\s+(?:please\s+)?",
        r"(?:remember|keep|save|note|store|not\s+forget)\b",
    ))
    .expect("static regex")
});

/// Whether the owner's `question` asks to store something rather than asks
/// a question; read only for an [`ALREADY_STORED`] reply.
///
/// Why: #13230 — "it's already stored" is the same reply for a true recall
/// ("What is my locker code?") and a false save ("Remember my W3 marker
/// ..."), so this one reply shape needs the request to tell them apart.
/// Every other claim is decided from the reply and the call record alone.
/// What: true when the message opens "can|could|would|will you (please)"
/// and a store verb ([`ASK_TO_STORE`]), or when it does not end in "?",
/// does not open as a question ([`QUESTION_OPENING`]) and holds a store
/// verb ([`STORE_VERB`]). An empty message is no request.
/// Test: `super::tests::store_claims_tests::a_remember_request_answered_already_stored_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_can_you_remember_request_answered_already_stored_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_recall_or_file_location_reply_is_unchanged`.
fn store_request(question: &str) -> bool {
    let q = question.trim();
    ASK_TO_STORE.is_match(q)
        || (!q.ends_with('?') && !QUESTION_OPENING.is_match(q) && STORE_VERB.is_match(q))
}

/// The line an `answer` stating a Slack result that `calls` does not back
/// gets, if any.
///
/// What: a sentence is a Slack claim when it states a result ([`SLACK_RESULT`])
/// or a count ([`SLACK_SEARCH`]) and names Slack ([`SLACK_NAMED`]), or states
/// a count and `question` names Slack. Result and count words are read in
/// `own` (the answer's own words); the Slack name is read with only quotes
/// blanked, so inline code may name it. With no successful `slack-mcp` call a
/// claim gets [`NO_SLACK_CALL`]; with one but no successful
/// `slack_search_messages`, a count gets [`NO_SLACK_SEARCH`]. #13526: with
/// no Slack tool offered (`slack_offered`) and none called, the turn had no
/// Slack in it, so a count that only the question ties to Slack is no Slack
/// claim; an answer sentence naming Slack still is (#13309 case 4). A
/// sentence that cannot be sliced counts as a search count, so the check
/// fails closed. A copy of either guard line is read as blank
/// ([`without_guard_lines`]).
/// Test: `super::tests::final_message_tests::the_no_slack_line_needs_a_slack_tool_offered_or_called`,
/// `super::tests::store_claims_tests::a_slack_result_with_no_slack_call_gets_the_no_slack_line`,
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
    slack_offered: bool,
) -> Option<&'static str> {
    let prefix = composed_name(SLACK_SERVER, "");
    let search = composed_name(SLACK_SERVER, SEARCH_MESSAGES);
    if calls.iter().any(|c| c.ok && c.name == search) {
        return None;
    }
    let slack_ok = calls.iter().any(|c| c.ok && c.name.starts_with(&prefix));
    // #13309: inline code may name Slack; result words stay read outside it.
    let named = without_guard_lines(answer, blanked(answer, &QUOTES));
    // #13309: a copy of the guard's own line is no Slack claim.
    let own = without_guard_lines(answer, own.to_string());
    // #13526: a question naming Slack makes a Slack turn only if Slack was in it.
    let slack_in_turn = slack_offered || slack_called(calls);
    let slack_turn = slack_in_turn && SLACK_NAMED.is_match(question);
    let mut claims = sentences(&own).filter_map(|range| {
        // #13309: a sentence that cannot be read is a claim, so it is never kept.
        let (Some(words), Some(names)) = (own.get(range.clone()), named.get(range)) else {
            return Some(true);
        };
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

/// Whether a `slack-mcp` tool was called, with any outcome.
fn slack_called(calls: &[ToolCallRecord]) -> bool {
    let prefix = composed_name(SLACK_SERVER, "");
    calls.iter().any(|c| c.name.starts_with(&prefix))
}

/// The byte ranges of `text`'s sentences, split at `.`, `!`, `?` and
/// newlines; each range is in order and on char boundaries, since every
/// delimiter is one ASCII byte. #13309: shared with [`super::count_claims`].
pub(super) fn sentences(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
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

/// The tools whose success backs a plain save claim (#13178 review).
const SAVE_TOOLS: &[&str] = &[SAVE_MARKDOWN_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME];

/// Successful proposal creation is not execution of the requested change.
///
/// What: a held memory save (#13600) has the same status but is no proposal:
/// its retry may have stored it, or no yes may be possible. The turn's end
/// ([`super::memory_forget::settle`]) says what became of it, and it backs no
/// save claim ([`stored`]).
/// Test: `super::tests::store_claims_tests::pending_write_is_not_a_completed_action`,
/// `super::tests::memory_source_tests::done_after_a_stored_retry_stands_alone`,
/// `super::tests::memory_source_tests::done_after_a_held_save_is_corrected_and_awaits_nothing`.
fn pending_write(call: &ToolCallRecord) -> bool {
    call.ok
        && call.name != MEMORY_REMEMBER_TOOL_NAME
        && is_write_class(&call.name)
        && call.text.contains("pending_approval")
        && serde_json::from_str::<serde_json::Value>(&call.text)
            .is_ok_and(|v| v["status"] == "pending_approval")
}

/// Whether `call` succeeded as a write: a `memory_remember` only when its
/// result says the fact was stored.
///
/// Why: #13230 — the call record, not anyone's wording, says whether a fact
/// was saved, and an unreadable record must never count as a save.
/// What: a `memory_remember` record backs a save only when `ok` and its text
/// parses as JSON whose `result.status` is `"stored"`, the daemon answer
/// `execute_in_palace` returns; an error, an empty or unparseable text, or
/// any other status is no save. Pending proposals never count as writes.
/// Test: `super::tests::store_claims_tests::an_error_or_unreadable_memory_write_result_is_not_a_save`.
pub(super) fn stored(call: &ToolCallRecord) -> bool {
    if call.name != MEMORY_REMEMBER_TOOL_NAME {
        return call.ok && !pending_write(call);
    }
    // #13230: fail closed — only a parsed "stored" status is a save.
    call.ok
        && serde_json::from_str::<serde_json::Value>(&call.text)
            .is_ok_and(|v| v["result"]["status"] == "stored")
}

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
             something; say plainly it was not saved. Describe the specific action unavailable here."
        );
    }
    format!(
        "{WRITE_LINE_PREFIX}{}. Only these save or change anything; every other tool only \
         reads. Say you saved, stored, remembered or noted something only after one of them \
         returned success in this turn; otherwise say plainly it was not saved.{memory} \
         Use this current list even if an older instruction describes all tools as read-only. \
         Respect explicit restrictions on particular actions and accounts. For a requested change, \
         use its exact tool and follow its approval rules. A pending approval is a proposal only. \
         Show the exact change for review. Report completion only after the action is confirmed. \
         If a particular action is missing, explain that limit without dismissing other capabilities.",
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

/// `text` with every copy of [`NO_SLACK_CALL`] or [`NO_SLACK_SEARCH`] in
/// `answer` blanked at the same offsets, its sentence ends kept.
///
/// Why: #13309 — a model can copy the guard's own line from replayed history,
/// and [`NO_SLACK_SEARCH`] reads as a Slack search count; the copy must not
/// replace the true content beside it.
/// What: `text` is `answer` with spans already blanked, byte for byte. Each
/// byte of a copy becomes a space except `.`, `!`, `?` and newline, so
/// [`sentences`] splits the text where it split it before. A copy whose ends
/// are not char boundaries of `text` stays, so it still counts.
/// Test: `super::tests::store_claims_tests::true_content_beside_a_copied_search_line_is_kept`,
/// `super::tests::store_claims_tests::true_content_beside_a_copied_no_slack_line_is_kept`,
/// `super::tests::store_claims_tests::a_copied_guard_line_does_not_hide_a_slack_failure_claim`,
/// `super::tests::store_claims_tests::a_copied_search_line_alone_is_no_search_count`.
fn without_guard_lines(answer: &str, mut text: String) -> String {
    for line in [NO_SLACK_CALL, NO_SLACK_SEARCH] {
        let blank: String = line
            .chars()
            .map(|c| {
                if matches!(c, '.' | '!' | '?' | '\n') {
                    c
                } else {
                    ' '
                }
            })
            .collect();
        for (start, _) in answer.match_indices(line) {
            let end = start + line.len();
            // #13309: fail closed — a copy that cannot be blanked still counts.
            if text.is_char_boundary(start) && text.is_char_boundary(end) {
                text.replace_range(start..end, &blank);
            }
        }
    }
    text
}

/// [`checked_for`] with no owner request, for the tests that check a bare
/// answer.
#[cfg(test)] // #13178: the asks call `qualified` with the request.
pub(crate) fn checked<'a>(answer: &'a str, calls: &[ToolCallRecord]) -> Cow<'a, str> {
    checked_for(answer, "", calls)
}

/// [`qualified`]'s answer alone, for the tests that check the text.
/// #13526: as in a turn that offered a Slack tool.
#[cfg(test)] // #13309: the asks call `qualified`, which also reports the Slack line.
pub(crate) fn checked_for<'a>(
    answer: &'a str,
    question: &str,
    calls: &[ToolCallRecord],
) -> Cow<'a, str> {
    qualified(answer, question, calls, true).0
}

/// Whether `registry` offers a `slack-mcp` tool (#13526).
/// Test: `super::tests::final_message_tests::a_registry_offers_slack_only_with_a_slack_mcp_tool`.
pub(crate) fn slack_offered(registry: &ToolRegistry) -> bool {
    let prefix = composed_name(SLACK_SERVER, "");
    registry
        .schemas()
        .iter()
        .filter_map(|s| s["function"]["name"].as_str())
        .any(|name| name.starts_with(&prefix))
}

/// `answer`, with [`NOT_SAVED`] or [`NOT_REMEMBERED`] appended when it
/// claims a save that `calls` does not back.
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
/// #13230: a save is "backed" only by a call [`stored`] accepts, so an
/// error or an unreadable `memory_remember` result counts as not saved.
/// `question` is read for the Slack check and, for an [`ALREADY_STORED`]
/// reply alone, by [`store_request`]: that reply with no [`SAVE_TOOLS`]
/// success gets [`NOT_SAVED`], or [`NOT_REMEMBERED`] after another write.
/// A reply that is only an acknowledgement ([`ACK_ONLY`]) is decided first:
/// [`NOT_SAVED`] when no acting call succeeded, else unchanged. A bare
/// "Noted" ([`BARE_NOTED`]) gets [`NOT_SAVED`] on the same test. A call
/// backs either only when [`stored`] accepts it and [`is_acting_class`]
/// names its class: a write, a `send_email`, a `copy` or a handoff proposal.
/// The rule is an allowlist: an unlisted tool, or a read the class table
/// does not name (`web_search`), backs no acknowledgement.
/// #13309: an answer stating a Slack result or failure with no successful
/// `slack-mcp` call ([`unbacked_slack_result`]) is replaced, whole, by
/// [`NO_SLACK_CALL`]; no other line is added, so no part of it, its closing
/// thread-name line included, reaches the owner. One stating a search count
/// with only other Slack calls succeeding keeps its text and gets
/// [`NO_SLACK_SEARCH`] before any save line, so a save line still ends the
/// answer; an answer already holding a no-Slack line gets no second one. The
/// Slack check runs before the early return for an answer already ending in
/// a save line; such an answer gets the search line after it.
/// Test: `super::tests::store_claims_tests::a_slack_result_with_no_slack_call_gets_the_no_slack_line`,
/// `super::tests::store_claims_tests::a_mixed_reply_with_an_unbacked_slack_claim_is_replaced_whole`,
/// `super::tests::store_claims_tests::a_slack_claim_before_a_copied_save_line_is_still_replaced`,
/// `super::tests::store_claims_tests::a_slack_claim_beside_a_copied_no_slack_line_is_still_replaced`,
/// `super::tests::store_claims_tests::a_channel_summary_after_a_successful_slack_read_keeps_its_text`,
/// `super::tests::store_claims_tests::a_search_count_before_a_copied_save_line_gets_the_search_line_after_it`,
/// `super::tests::store_claims_tests::a_search_count_already_holding_the_search_line_keeps_one`,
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
/// `super::tests::store_claims_tests::a_bare_noted_with_no_write_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::each_13230_phrasing_answered_with_a_save_claim_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::each_13230_phrasing_after_a_stored_write_or_with_no_claim_is_unchanged`,
/// `super::tests::store_claims_tests::an_error_or_unreadable_memory_write_result_is_not_a_save`,
/// `super::tests::store_claims_tests::a_remember_request_answered_done_with_no_write_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_remember_request_answered_already_stored_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_can_you_remember_request_answered_already_stored_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_bare_acknowledgement_with_no_write_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_bare_acknowledgement_or_noted_after_another_write_is_unchanged`,
/// `super::tests::store_claims_tests::an_acknowledgement_after_a_successful_send_or_listed_write_is_unchanged`,
/// `super::tests::store_claims_tests::an_acknowledgement_after_a_failed_send_or_only_a_read_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::an_acknowledgement_after_only_a_web_search_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_recall_or_file_location_reply_is_unchanged`,
/// `super::tests::store_claims_tests::a_remember_or_correction_request_answered_noted_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::an_ordinary_question_is_not_flagged`,
/// `super::tests::store_claims_tests::a_remember_request_after_a_successful_memory_write_is_unchanged`,
/// `super::tests::store_claims_tests::a_save_claim_is_backed_by_a_file_save_but_a_memory_claim_is_not`,
/// `super::tests::store_claims_tests::a_thread_turn_reads_the_request_too`,
/// `super::tests::store_claims_tests::a_task_instruction_or_task_input_correction_is_not_flagged`,
/// #13309: after the Slack check, an answer asserting a match or count that
/// no successful read in `calls` backs ([`count_claims::unbacked`]) is
/// replaced, whole, by [`count_claims::NO_TOOL_RESULT`], before either early
/// return.
/// The second value is true when the guard found an unbacked Slack claim
/// ([`unbacked_slack_result`]): it replaced the answer by [`NO_SLACK_CALL`],
/// added [`NO_SLACK_SEARCH`], or found a no-Slack line already beside the
/// claim; or when it replaced an unbacked match or count. A copied guard line
/// alone is no claim, so it reports false.
/// #13309 — a plain-ask turn the guard gave its
/// no-Slack line stays out of the turn log, read from the guard's own
/// decision, never from the text. #13526: `slack_offered` is
/// whether the turn's registry held a `slack-mcp` tool ([`unbacked_slack_result`]).
/// Test: `super::tests::store_claims_tests::the_not_saved_line_goes_before_a_closing_thread_name_line`,
/// `super::tests::turn_left_out_tests::a_failed_call_or_a_slack_qualified_answer_is_not_logged`,
/// `super::tests::turn_left_out_tests::a_replaced_slack_claim_is_not_logged_and_says_why`,
/// `super::tests::store_claims_tests::a_search_count_already_holding_the_search_line_keeps_one`,
/// `super::tests::store_claims_tests::a_search_count_beside_a_copied_no_slack_line_still_gets_the_search_line`,
/// `super::tests::final_message_tests::the_no_slack_line_needs_a_slack_tool_offered_or_called`,
/// `super::tests::final_message_tests::a_slack_turn_count_is_replaced_name_line_and_all`,
/// `super::tests::unbacked_claim_cases_tests::a_fictional_match_claim_with_no_tool_call_is_replaced_and_not_logged`,
/// `super::tests::unbacked_claim_cases_tests::a_bare_count_restated_from_history_with_no_call_is_replaced_and_not_logged`.
#[cfg(test)] // #13309: only tests call this; production uses qualified_with_state.
pub(crate) fn qualified<'a>(
    answer: &'a str,
    question: &str,
    calls: &[ToolCallRecord],
    slack_offered: bool,
) -> (Cow<'a, str>, bool) {
    qualified_with_state(answer, question, "", calls, slack_offered, None)
}

/// [`qualified`] for a turn whose system prompt carried the saved-state
/// block `state` ("" for none), which [`count_claims::unbacked`] reads.
///
/// Why: #13309 — "You have 3 commitments remaining" restates the state
/// block, so no tool call has to back it.
/// What: [`qualified`]'s checks, with `state` passed to the match and count
/// check. #14330: with a delivered `file`, a Slack claim stands when no Slack
/// tool was called, and a match or count as [`file_claims::verdict`] says, each
/// with one line naming the file; every other check stays.
/// Test: `super::tests::unbacked_claim_cases_tests::a_count_the_state_block_states_passes_with_no_call`,
/// `super::tests::attachments_guard_tests::a_file_backs_no_claim_of_a_write`,
/// `super::tests::attachments_guard_tests::a_slack_claim_with_a_file_stands_only_without_a_slack_call`.
pub(crate) fn qualified_with_state<'a>(
    answer: &'a str,
    question: &str,
    state: &str,
    calls: &[ToolCallRecord],
    slack_offered: bool,
    file: Option<&FileRead>,
) -> (Cow<'a, str>, bool) {
    // #13237: the checks and the line go before a closing thread-name line.
    // #13197: `split_name` keeps a nameless answer byte for byte; trim here.
    let kept = super::writing::split_name(answer).0.trim_end();
    let own = own_words(answer);
    // #13309: the Slack check runs before either early return can skip it.
    let mut unbacked = unbacked_slack_result(answer, &own, question, calls, slack_offered);
    // #14330: with a file and no Slack call, the Slack claim can only be the file's.
    let mut from_file = unbacked.is_some() && file.is_some() && !slack_called(calls);
    if from_file {
        unbacked = None;
    }
    // #13309: a Slack claim with no Slack call behind it is replaced whole.
    if unbacked == Some(NO_SLACK_CALL) {
        return (Cow::Borrowed(NO_SLACK_CALL), true);
    }
    // #13309: so is a match or count no tool result backs, whatever it names.
    // #13309: a count the turn's state block states is no lookup.
    for claim in count_claims::unbacked(&own, &own_words(kept), question, state, calls) {
        // #14330: with a file, only a tool of the claim's own source decides.
        let sentence = answer.get(claim).unwrap_or(answer);
        let verdict = file.map_or(Verdict::Replace, |_| {
            file_claims::verdict(sentence, answer, question, calls)
        });
        match verdict {
            Verdict::Replace => return (Cow::Borrowed(count_claims::NO_TOOL_RESULT), true),
            Verdict::KeepWithLine => from_file = true,
            Verdict::Keep => {}
        }
    }
    let (checked, left_out) = saves_checked(answer, kept, &own, question, calls, unbacked);
    match file.filter(|_| from_file) {
        Some(file) => {
            let checked = file_claims::with_line(&checked, file.files);
            (Cow::Owned(checked), left_out)
        }
        None => (checked, left_out),
    }
}

/// The save, store and acknowledgement checks of [`qualified_with_state`]
/// over `answer`, whose body is `kept` and own words `own`; `unbacked` is the
/// Slack line it gets, if any. #14330: split out, unchanged.
/// Test: `super::tests::store_claims_tests` — the save cases.
fn saves_checked<'a>(
    answer: &'a str,
    kept: &str,
    own: &str,
    question: &str,
    calls: &[ToolCallRecord],
    unbacked: Option<&'static str>,
) -> (Cow<'a, str>, bool) {
    // #13309: a search count keeps its text; only the very line it would add is not repeated.
    let slack = unbacked.filter(|note| !kept.contains(*note));
    if kept.ends_with(NOT_SAVED) || kept.ends_with(NOT_REMEMBERED) {
        return match slack {
            Some(note) => (Cow::Owned(super::writing::with_note(answer, note)), true),
            None => (Cow::Borrowed(answer), unbacked.is_some()),
        };
    }
    // #13230: the write results decide, read by `stored`, never the owner's phrasing.
    let succeeded = |names: &[&str]| {
        calls
            .iter()
            .any(|c| stored(c) && names.contains(&c.name.as_str()))
    };
    let wrote = calls.iter().any(|c| stored(c) && is_write_class(&c.name));
    // #13230: an acknowledgement confirms only a successful call of a listed
    // acting class; an unlisted or `None`-class tool (`web_search`) backs none.
    let acted = calls.iter().any(|c| stored(c) && is_acting_class(&c.name));
    let line = if ACK_ONLY.is_match(own_words(kept).trim()) {
        if calls.iter().any(pending_write) {
            return (
                Cow::Borrowed("I'm waiting for your approval before making that change."),
                unbacked.is_some(),
            );
        }
        (!acted).then_some(NOT_SAVED)
    } else if MEMORY_CLAIM.is_match(own) && !succeeded(&[MEMORY_REMEMBER_TOOL_NAME]) {
        // #13178 criterion 1: only a successful `memory_remember` backs a store.
        Some(if wrote { NOT_REMEMBERED } else { NOT_SAVED })
    } else if SAVE_CLAIM.is_match(own) && !succeeded(SAVE_TOOLS) {
        // #13178 review: a calendar, task or forget write is no save.
        Some(NOT_SAVED)
    } else if BARE_NOTED.is_match(own) && !acted {
        // #13230: "Noted for Friday" may confirm a calendar write; with none it claims a note.
        Some(NOT_SAVED)
    } else if ALREADY_STORED.is_match(own) && store_request(question) && !succeeded(SAVE_TOOLS) {
        // #13230: "already stored" answering a store request, with no save, is a false save.
        Some(if wrote { NOT_REMEMBERED } else { NOT_SAVED })
    } else {
        None
    };
    if line.is_none() && slack.is_none() {
        return (Cow::Borrowed(answer), unbacked.is_some());
    }
    let mut out = answer.to_string();
    for note in [slack, line].into_iter().flatten() {
        super::writing::append_note(&mut out, note);
    }
    (Cow::Owned(out), unbacked.is_some())
}
