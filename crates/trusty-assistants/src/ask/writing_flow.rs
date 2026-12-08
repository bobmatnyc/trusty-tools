//! A writing turn is complete only with its article and teaser in this
//! thread (#12832 criterion 10).
//!
//! Why: in the writing UAT the assistant proposed a handoff and the thread
//! held zero files; a handoff, or one file of the two, read as a finished
//! writing flow. Architect ruling: the flow is met only when the article and
//! the teaser are both saved in the ask's own thread.
//! What: [`settled`] acts on a question that asks to produce an article and a
//! teaser ([`asks_for_both`]). It counts this turn's `save_markdown` saves
//! whose file sits directly in this ask's thread store
//! (`<home>/attachments/<session>/`) and exists there; any other save does
//! not count. With both artifacts covered ([`missing`]) the answer is
//! returned byte for byte; otherwise [`INCOMPLETE`] and the missing artifacts
//! are appended, whatever the answer or a handoff says.
//! Test: `super::tests::writing_flow_tests`,
//! `super::tests::writing_flow_unit_tests`.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::live_state::ToolCallRecord;
use super::save_markdown::saved_files;
use super::writing::append_note;
use crate::assistants::AssistantHome;

/// The head of the note an incomplete writing flow gets.
pub const INCOMPLETE: &str = "The writing flow is not complete:";

/// The artifacts the writing flow owes, in the order they are named.
const ARTIFACTS: [&str; 2] = ["article", "teaser"];

/// A verb asking for the artifacts to be produced.
static PRODUCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:write|draft|produce|create|make|prepare|compose|generate|save|export|deliver)\b",
    )
    .expect("static regex")
});

/// The word `article`, singular or plural.
static ARTICLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\barticles?\b").expect("static regex"));

/// The word `teaser`, singular or plural.
static TEASER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bteasers?\b").expect("static regex"));

/// Whether `question` asks to produce an article and a teaser: a produce
/// verb and both nouns.
/// Test: `super::tests::writing_flow_unit_tests::a_question_not_asking_for_both_is_unchanged`.
pub fn asks_for_both(question: &str) -> bool {
    PRODUCE.is_match(question) && ARTICLE.is_match(question) && TEASER.is_match(question)
}

/// The file names this turn saved directly in `<home>/attachments/<session>/`
/// that exist on disk, in call order.
fn in_thread(calls: &[ToolCallRecord], home: &AssistantHome, session: &str) -> Vec<String> {
    let dir = home.attachments_dir().join(session);
    saved_files(calls)
        .into_iter()
        .filter(|(_, path)| {
            let path = Path::new(path);
            path.parent() == Some(dir.as_path()) && path.is_file()
        })
        .map(|(file, _)| file)
        .collect()
}

/// The [`ARTIFACTS`] that `files` do not cover.
///
/// What: a file name holding `teaser` covers the teaser, else one holding
/// `article` covers the article; each file covers one artifact at most. A
/// file naming neither covers the first artifact still open, so an article
/// titled without the word ("blue-shelf.md") is no false flag.
/// Test: `super::tests::writing_flow_unit_tests::files_cover_the_article_and_teaser_by_name_or_in_order`.
pub fn missing(files: &[String]) -> Vec<&'static str> {
    let mut open: Vec<&'static str> = ARTIFACTS.to_vec();
    let mut spare = 0usize;
    for file in files {
        let lower = file.to_ascii_lowercase();
        // `teaser` first: "article-teaser.md" is the teaser.
        match ["teaser", "article"].iter().find(|a| lower.contains(**a)) {
            Some(artifact) => open.retain(|a| a != artifact),
            None => spare += 1,
        }
    }
    open.into_iter().skip(spare).collect()
}

/// `answer`, with [`INCOMPLETE`] appended when this turn was asked for an
/// article and a teaser and did not save both in its own thread store.
///
/// Why: #12832 criterion 10 — a handoff without these artifacts does not
/// satisfy the writing flow; nor does one of the two.
/// What: see the module docs; `session` is the attachments session this
/// ask's `save_markdown` writes into ([`super::AskEngine::file_session`]).
/// A turn left incomplete logs one warn line with the missing count.
/// Test: `super::tests::writing_flow_tests::a_handoff_without_the_article_and_teaser_does_not_complete_the_writing_flow`,
/// `super::tests::writing_flow_tests::one_saved_artifact_of_two_is_reported_incomplete`,
/// `super::tests::writing_flow_unit_tests::a_save_outside_this_threads_store_does_not_count`.
pub fn settled(
    answer: &str,
    question: &str,
    calls: &[ToolCallRecord],
    home: &AssistantHome,
    session: &str,
) -> String {
    if !asks_for_both(question) {
        return answer.to_string();
    }
    let open = missing(&in_thread(calls, home, session));
    if open.is_empty() {
        return answer.to_string();
    }
    tracing::warn!(
        missing = open.len(),
        "ask: the writing flow ended without its article and teaser in this thread"
    );
    let named: Vec<String> = open.iter().map(|a| format!("the {a}")).collect();
    let verb = if named.len() == 1 { "was" } else { "were" };
    let mut out = answer.to_string();
    append_note(
        &mut out,
        &format!(
            "{INCOMPLETE} {} {verb} not saved in this thread.",
            named.join(" and ")
        ),
    );
    out
}
