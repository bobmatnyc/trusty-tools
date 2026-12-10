//! Save claims against the turn's write calls (#13178, option B).
//!
//! Why: an ask answered "Stored!" and "I've noted that ..." with no
//! `memory_remember` in the turn, so the owner believed a fact was saved
//! that was not. The prompt also said the tools were read-only apart from
//! `send_email` and `save_markdown`, though the turn held the memory writes.
//! What: [`write_tools_line`] names the turn's write tools, read from the
//! registry the model is given and classed by [`is_write_class`], and says a
//! save claim needs one of them to succeed. [`checked`] appends [`NOT_SAVED`]
//! to an answer whose own words claim a save ([`claims_a_save`]) when no
//! write-class call succeeded in the turn. An absent call record is an empty
//! one, so the claim fails closed.
//! Test: `super::tests::store_claims_tests` — the whole module.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;
use trusty_code::tools::ToolRegistry;

use super::about_me::is_write_class;
use super::live_state::{ToolCallRecord, fenced};

/// The start of the system-message line naming the turn's write tools.
pub(crate) const WRITE_LINE_PREFIX: &str = "Write tools in this turn: ";

/// The line appended to an answer whose save claim no write call backs.
pub const NOT_SAVED: &str = "Not saved: no save tool ran successfully in this turn, so nothing \
     in this reply was saved or stored.";

/// A claim, in the assistant's own words, that this turn saved something.
///
/// What: first-person "I've/I have/we've saved|stored|noted|remembered|
/// recorded", "I saved|stored", "I'll/I will remember", "it's/that's/this is
/// now|safely saved|stored", "it/that has been saved|stored", "saved|stored|
/// noted (it|that) for later", and a bare "Saved!"/"Stored!" sentence. A
/// negation ("I have not saved") and "already" ("I've already saved",
/// a claim about an earlier turn) do not match.
static CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?im)\b(?:I|we)(?:['’]ve|\s+have)\s+(?:(?:now|just|also)\s+)?",
        r"(?:saved|stored|noted|remembered|recorded)\b",
        r"|\b(?:I|we)\s+(?:(?:just|also)\s+)?(?:saved|stored)\b",
        r"|\b(?:I|we)(?:['’]ll|\s+will)\s+(?:(?:now|also|always)\s+)?remember\b",
        r"|\b(?:it|that|this)(?:['’]s|\s+is)\s+(?:now|safely)\s+(?:saved|stored)\b",
        r"|\b(?:it|that)\s+has\s+been\s+(?:saved|stored)\b",
        r"|\b(?:saved|stored|noted)\s+(?:(?:it|that)\s+)?for\s+later\b",
        r"|(?:^|[.!?]\s+)(?:saved|stored)\s*[!.]",
    ))
    .expect("static regex")
});

/// Inline code and quoted text: not the assistant's own words.
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"`[^`\n]*`|"[^"\n]*"|“[^”\n]*”"#).expect("static regex"));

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
    if names.is_empty() {
        return format!(
            "{WRITE_LINE_PREFIX}none. Never say you saved, stored, remembered or noted \
             something; say plainly it was not saved."
        );
    }
    format!(
        "{WRITE_LINE_PREFIX}{}. Only these save or change anything; every other tool only \
         reads, whatever is said above. Say you saved, stored, remembered or noted something \
         only after one of them returned success in this turn; otherwise say plainly it was \
         not saved.",
        names.join(", ")
    )
}

/// Whether `text`, outside fenced code, inline code and quotes, holds a
/// [`CLAIM`].
/// Test: `super::tests::store_claims_tests::ordinary_uses_of_the_words_are_unchanged`.
fn claims_a_save(text: &str) -> bool {
    let mut own = text.to_string();
    // #13178: blank what is not the assistant's own words, keeping offsets.
    for range in fenced(text)
        .into_iter()
        .chain(QUOTED.find_iter(text).map(|m| m.range()))
    {
        own.replace_range(range.clone(), &" ".repeat(range.len()));
    }
    CLAIM.is_match(&own)
}

/// `answer`, with [`NOT_SAVED`] appended when it claims a save that no
/// successful write-class call in `calls` backs.
///
/// Why: #13178 part 2 — prompt wording does not bind a model, so the owner
/// must never see an unqualified save claim from a turn that saved nothing.
/// What: unchanged (borrowed) when any call in `calls` is a successful
/// [`is_write_class`] tool, when the answer makes no [`claims_a_save`]
/// claim, or when it already ends in [`NOT_SAVED`]. Otherwise the answer is
/// kept and [`NOT_SAVED`] follows on its own paragraph: the model's text may
/// hold the requested answer, so it is qualified, not cut. An empty `calls`
/// (no record) counts as nothing saved.
/// Test: `super::tests::store_claims_tests::a_save_claim_with_no_write_call_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_save_claim_after_a_failed_write_gets_the_not_saved_line`,
/// `super::tests::store_claims_tests::a_save_claim_after_a_successful_memory_write_is_unchanged`,
/// `super::tests::store_claims_tests::ordinary_uses_of_the_words_are_unchanged`.
pub(crate) fn checked<'a>(answer: &'a str, calls: &[ToolCallRecord]) -> Cow<'a, str> {
    if calls.iter().any(|c| c.ok && is_write_class(&c.name)) {
        return Cow::Borrowed(answer);
    }
    if answer.trim_end().ends_with(NOT_SAVED) || !claims_a_save(answer) {
        return Cow::Borrowed(answer);
    }
    Cow::Owned(format!("{}\n\n{NOT_SAVED}", answer.trim_end()))
}
