//! The timing-only reply and the prompt's slot block (#14017).
//!
//! Why: #14017 criterion 1 — a request that is only about timing, or only a
//! timing draft, is answered from the calculation with no model call; a mixed
//! request reaches the model with slots, never with a computed clock.
//! What: [`timing_only`] renders the reply when every sentence of the owner's
//! text is a fact the calculation used, a closed-list arrival question or the
//! one draft template; anything else is a mixed turn, so no request is
//! dropped. [`slot_block`] is the system-prompt block naming the slots.
//! Test: `super::super::tests::time_math` — the timing-only tests there.

use std::sync::LazyLock;

use regex::Regex;

use super::super::config::AskKind;
use super::super::owner_turns::AskOrigin;
use super::turn::{Basis, CLOCK, DURATION, TurnTime, clock_spans, draft_sentence};
use super::{facts, is_quoted_draft, owner_text, sentence_spans, whole_message_fact};

/// The heading of the system-prompt slot block.
pub(crate) const SLOTS_HEADING: &str = "## Arrival time slots";

/// The closed list of arrival questions a timing-only ask may hold.
static QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:so |and |ok,? |okay,? )?(?:(?:will|can|do|would|could) i make it(?: on time| in time)?|(?:am|will) i (?:be |going to be |gonna be )?(?:late|on time|early|in time)|(?:will|can|do) i get there(?: on time| in time)?|am i running late|how (?:late|early) (?:will|am) i(?: be)?|when (?:will|do) i (?:arrive|get there)|what(?:'s| is) my eta)(?:,? and by how much)?$",
    )
    .expect("the arrival question pattern compiles")
});

/// The draft template: "text|tell|message <who> <what>", "let <who> know
/// <what>", or #14017 "draft a (short) text to <who> with my ETA".
static DRAFT_ASK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:(?:text|tell|message) ((?:the |my )?[a-z]+)|let ((?:the |my )?[a-z]+) know) (?:my eta|when i'll arrive|when i will arrive|i'm late|i am late|i'm running late)$|^draft (?:a |an )?(?:short |quick |brief )?(?:text|message|note|reply)(?: message)? (?:to|for) ((?:the |my )?[a-z]+) (?:with|giving|saying) (?:my eta|when i'll arrive|when i will arrive)$",
    )
    .expect("the draft template pattern compiles")
});

/// #14017: the closed list of no-send lines a timing-only ask may hold; the
/// timing-only reply sends nothing.
static NO_SEND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:do not|don't|dont) send (?:anything|it|this|that|the text|the message|it yet|anything yet)$",
    )
    .expect("the no-send pattern compiles")
});

/// #14017 (A2): the closed vocabulary of a fact sentence once its clocks
/// and durations are out. Any other word makes the turn mixed.
const FACT_WORDS: &str = "a an the i i'm i'll my it it's is was will be and but then now at by to of from in \
                          on instead confirmed actual due scheduled expected arrival arrive arrives arriving \
                          train shuttle bus flight ferry tram taxi car lands leave leaves leaving depart \
                          departs walk walking drive driving ride travel trip takes take need needs \
                          appointment meeting starts start tomorrow today next day station there h hr hrs min \
                          mins";

/// #14017 (N1): fact phrases of the live prompts, removed before the word check.
static FACT_PHRASES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:same time ?zone|work shuttle)\b").expect("the fact phrase pattern compiles")
});

/// Whether `sentence` is only a fact: every clock is a strict [`CLOCK`] the
/// matcher reads, and with the clocks, durations and [`FACT_PHRASES`]
/// removed every word left is a number or in [`FACT_WORDS`].
/// Test: `super::super::tests::time_math::a_fact_sentence_with_another_request_is_mixed`,
/// `super::super::tests::time_math::the_live_arrival_prompts_render_with_no_model_call`.
fn is_fact_sentence(sentence: &str) -> bool {
    let spans = clock_spans(sentence);
    if spans.len() != CLOCK.find_iter(sentence).count() {
        return false;
    }
    let mut rest = sentence.to_string();
    for span in spans.into_iter().rev() {
        rest.replace_range(span, " ");
    }
    let rest = DURATION.replace_all(&rest, " ");
    FACT_PHRASES
        .replace_all(&rest, " ")
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|word| !word.is_empty())
        .all(|word| {
            word.chars().all(|c| c.is_ascii_digit())
                || FACT_WORDS.split(' ').any(|fact| fact == word)
        })
}

/// The reply to a timing-only ask, or `None` for every other turn.
///
/// Why: #14017 criterion 1 — a timing-only request is rendered straight from
/// the computed result, with no model call.
/// What: an everyday ask ([`owner_text`]) with a [`facts`] match. A whole
/// message clock shift or interval ([`whole_message_fact`]) renders its
/// value. Otherwise each sentence of the owner's text must be a fact
/// sentence (a clock or a duration, and only [`is_fact_sentence`] words), a
/// [`QUESTION`], a [`NO_SEND`] line, a quoted earlier draft that asks for
/// nothing ([`is_quoted_draft`]) or at
/// most one [`DRAFT_ASK`]; any other sentence is a mixed turn and
/// gives `None`. An arrival renders [`TurnTime::engine_line`], plus the
/// draft when the template matched; an unclear fact renders its question.
/// Test: `super::super::tests::time_math::timing_only_case_a_renders_with_no_model_call`,
/// `super::super::tests::time_math::timing_only_case_b_renders_with_no_model_call`,
/// `super::super::tests::time_math::timing_only_draft_request_renders_the_draft_with_no_model_call`,
/// `super::super::tests::time_math::a_value_question_renders_the_computed_value`,
/// `super::super::tests::time_math::an_unclear_timing_question_asks_for_facts_with_no_model_call`,
/// `super::super::tests::time_math::a_quoted_draft_sentence_with_a_request_is_mixed`.
pub(crate) fn timing_only(
    kind: AskKind,
    origin: Option<AskOrigin>,
    question: &str,
) -> Option<String> {
    let owner = owner_text(kind, origin, question)?;
    let time = TurnTime::of(kind, origin, question, &[]);
    if whole_message_fact(owner).is_some() {
        return time.engine_line();
    }
    facts(owner)?;
    let lower = owner.to_lowercase().replace('’', "'");
    let mut draft_for: Option<String> = None;
    for span in sentence_spans(&lower) {
        let sentence = span.trim().trim_end_matches(['.', '?', '!']).trim();
        // #14017: a no-send line and a quoted earlier draft ask for nothing.
        if sentence.is_empty()
            || QUESTION.is_match(sentence)
            || NO_SEND.is_match(sentence)
            || is_quoted_draft(sentence)
        {
            continue;
        }
        if !clock_spans(sentence).is_empty() || DURATION.is_match(sentence) {
            if !is_fact_sentence(sentence) {
                return None;
            }
            continue;
        }
        let who = DRAFT_ASK
            .captures(sentence)
            .and_then(|c| c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)))?;
        if draft_for.replace(who.as_str().to_string()).is_some() {
            return None;
        }
    }
    let line = time.engine_line()?;
    Some(match (time.basis(), draft_for) {
        (Some(Basis::Arrival(a)), Some(who)) => format!(
            "{line}\n\nDraft, not sent, for {who}:\n> {}",
            draft_sentence(a)
        ),
        _ => line,
    })
}

/// The slot block for an arrival turn the model answers.
const ARRIVAL_SLOTS: &str = "The engine computed this message's arrival; it gives you no \
computed value, and any clock you write is checked. Write these slots where the reply needs \
them, exactly as shown, and the engine fills \
them:\n- {{ARRIVAL}}: the computed arrival line\n- {{ETA}}: the arrival time; {{MARGIN}}: the \
margin in words; {{VERDICT}}: late, early or on time\n- {{ARRIVAL_DRAFT}}: the ETA sentence for \
a message or a draft\n- {{APPOINTMENT}} and {{LEAVE}}: the owner's stated times, in the reply \
only, never in a draft or a tool argument\nNever write a clock time, a margin or an on-time or \
late verdict yourself, in the reply or in a tool argument.";

/// The slot block for a clock shift or interval the model answers.
const VALUE_SLOTS: &str = "The engine computed this message's time result; it gives you no \
computed value, and any clock you write is checked. Write {{ARRIVAL}} where the reply needs it. \
Never write the result or any clock time yourself.";

/// The system-prompt block naming this turn's slots, or an empty string.
///
/// Why: #14017 design 2 — the engine gives the model no computed value, and
/// any clock the model writes is checked against the calculation.
/// What: from [`TurnTime::of`] over the owner's text with no calls: an
/// arrival or a value gets its slot list under [`SLOTS_HEADING`]; an unclear
/// fact gets the reason and the order to ask for the missing facts; a
/// words-only turn or a turn with no basis gets nothing. Holds no clock.
/// Test: `super::super::tests::time_math::the_model_never_sees_a_computed_clock`,
/// `super::super::tests::time_math::both_roles_render_the_same_line`.
pub(crate) fn slot_block(kind: AskKind, origin: Option<AskOrigin>, question: &str) -> String {
    let time = TurnTime::of(kind, origin, question, &[]);
    let body = match time.basis() {
        Some(Basis::Arrival(_)) => ARRIVAL_SLOTS.to_string(),
        Some(Basis::Value(_)) => VALUE_SLOTS.to_string(),
        Some(Basis::Unclear(why)) if !time.words_only() => format!(
            "The engine could not compute this message's timing: {why}. Ask for the missing \
             facts. Never state an arrival time, a margin or an on-time or late verdict, and \
             never write a clock time."
        ),
        _ => return String::new(),
    };
    format!("\n\n{SLOTS_HEADING}\n{body}\nHandle every other request in the message as usual.")
}
