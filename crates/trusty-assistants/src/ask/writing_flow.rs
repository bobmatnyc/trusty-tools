//! A writing turn is complete only with its article and teaser in this
//! thread (#12832 criterion 10).
//!
//! Why: in the writing UAT the assistant proposed a handoff and the thread
//! held zero files; a handoff, or one file of the two, read as a finished
//! writing flow. Architect ruling: the flow is met only when the article and
//! the teaser are both saved in the ask's own thread.
//! What: [`settled`] acts on a request for an article and a teaser
//! ([`asks_for_both`]). A thread's own store ([`Store::Thread`]: a thread ask
//! or a UI files session) counts every markdown file listed in it, earlier
//! turns included. The plain ask's store is shared by every plain ask
//! ([`Store::Ask`]), so there only this turn's saves count. With both
//! artifacts covered ([`missing`]) the answer is returned byte for byte;
//! otherwise [`INCOMPLETE`] and the missing artifacts are appended, whatever
//! the answer or a handoff says. A store that cannot be listed is never
//! read as complete.
//! Test: `super::tests::writing_flow_tests`,
//! `super::tests::writing_flow_unit_tests`.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::live_state::ToolCallRecord;
use super::save_markdown::saved_files;
use super::writing::append_note;
use crate::assistants::AssistantHome;
use crate::attachments::AttachmentStore;

/// The head of the note an incomplete writing flow gets.
pub const INCOMPLETE: &str = "The writing flow is not complete:";

/// The artifacts the writing flow owes, in the order they are named.
const ARTIFACTS: [&str; 2] = ["article", "teaser"];

/// Where an ask's files are judged; each holds the attachments session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Store {
    /// A thread's own store: every file in it belongs to this thread.
    Thread(String),
    /// The plain ask's store, shared by every plain ask: only this turn's
    /// saves belong to this ask.
    Ask(String),
}

/// The word `article`, singular or plural.
static ARTICLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\barticles?\b").expect("static regex"));

/// The word `teaser`, singular or plural.
static TEASER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bteasers?\b").expect("static regex"));

/// The two nouns joined as one pair: "an article and a teaser", "the article
/// plus the teaser", "teaser, article".
static PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:articles?|teasers?)\s*(?:,\s*(?:and\s+)?|(?:and|plus|with|&|\+)\s+)(?:(?:a|an|the|its|one)\s+)?(?:[\w'-]+\s+){0,2}?(?:articles?|teasers?)\b",
    )
    .expect("static regex")
});

/// A word asking for something to be made or handed over.
static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:(?:re)?writ\w*|draft\w*|produc\w*|creat\w*|mak(?:e|ing)|prepar\w*|compos\w*|generat\w*|sav(?:e|ed|ing)|export\w*|deliver\w*|giv(?:e|ing)|need|want|turn\w*)\b",
    )
    .expect("static regex")
});

/// Whether `question` asks for an article and a teaser: both nouns, either
/// joined as a pair or beside a request word. "What is the teaser of this
/// article?" is neither.
/// Test: `super::tests::writing_flow_unit_tests::each_request_for_both_runs_the_check`,
/// `super::tests::writing_flow_unit_tests::a_question_not_asking_for_both_is_unchanged`.
pub fn asks_for_both(question: &str) -> bool {
    ARTICLE.is_match(question)
        && TEASER.is_match(question)
        && (PAIR.is_match(question) || REQUEST.is_match(question))
}

/// `file` lower case without `.md` and without the store's `.<8 hex>`
/// same-name suffix: two saves under one title share it.
fn stem_of(file: &str) -> String {
    let lower = file.to_ascii_lowercase();
    let base = lower.strip_suffix(".md").unwrap_or(lower.as_str());
    let base = match base.rsplit_once('.') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_hexdigit()) => {
            head
        }
        _ => base,
    };
    base.to_string()
}

/// The artifact `file`'s name holds as a whole word, `teaser` before
/// `article`; `None` for any other name.
/// Test: `super::tests::writing_flow_unit_tests::files_cover_the_article_and_teaser_by_name_or_in_order`.
pub fn artifact_of(file: &str) -> Option<&'static str> {
    let stem = stem_of(file);
    let words: Vec<&str> = stem
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |noun: &str| {
        words
            .iter()
            .any(|w| *w == noun || w.strip_suffix('s') == Some(noun))
    };
    if has("teaser") {
        Some("teaser")
    } else if has("article") {
        Some("article")
    } else {
        None
    }
}

/// The [`ARTIFACTS`] that `files` do not cover.
///
/// What: files sharing a [`stem_of`] are one save (the same title saved
/// again). Each other file covers its [`artifact_of`]; a file naming
/// neither covers the first artifact still open, so an article titled
/// without the word ("blue-shelf.md") is no false flag.
/// Test: `super::tests::writing_flow_unit_tests::files_cover_the_article_and_teaser_by_name_or_in_order`.
pub fn missing(files: &[String]) -> Vec<&'static str> {
    let mut open: Vec<&'static str> = ARTIFACTS.to_vec();
    let mut stems: Vec<String> = Vec::new();
    let mut spare = 0usize;
    for file in files {
        let stem = stem_of(file);
        // #12832 crit 10: the same title saved twice is one artifact.
        if stems.contains(&stem) {
            continue;
        }
        stems.push(stem);
        match artifact_of(file) {
            Some(artifact) => open.retain(|a| *a != artifact),
            None => spare += 1,
        }
    }
    open.into_iter().skip(spare).collect()
}

/// The markdown files listed in `session`'s store that sit directly in its
/// folder and exist; `Err` when the store cannot be listed.
fn listed(home: &AssistantHome, session: &str) -> Result<Vec<String>, String> {
    let dir = home.attachments_dir().join(session);
    let rows = AttachmentStore::for_home(home)
        .list(session)
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter(|r| r.stored_path.parent() == Some(dir.as_path()) && r.stored_path.is_file())
        .filter_map(|r| {
            r.stored_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        })
        .filter(|n| n.to_ascii_lowercase().ends_with(".md"))
        .collect())
}

/// The file names this turn saved directly in `session`'s folder that exist.
fn saved_here(calls: &[ToolCallRecord], home: &AssistantHome, session: &str) -> Vec<String> {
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

/// `answer`, with [`INCOMPLETE`] appended when this turn was asked for an
/// article and a teaser and `store` does not hold both for it.
///
/// Why: #12832 criterion 10 — a handoff without these artifacts does not
/// satisfy the writing flow; nor does one of the two.
/// What: see the module docs. Every note is true of `store` at reply time:
/// "not saved in this thread" for a [`Store::Thread`] listing, "not saved by
/// this ask" for a [`Store::Ask`], and "could not be read" when the listing
/// fails. A turn left incomplete logs one warn line.
/// Test: `super::tests::writing_flow_tests::a_handoff_without_the_article_and_teaser_does_not_complete_the_writing_flow`,
/// `super::tests::writing_flow_tests::one_saved_artifact_of_two_is_reported_incomplete`,
/// `super::tests::writing_flow_tests::another_plain_asks_file_never_completes_this_ask`,
/// `super::tests::writing_flow_tests::a_follow_up_in_a_files_session_counts_the_earlier_turns_files`,
/// `super::tests::writing_flow_unit_tests::a_save_outside_this_threads_store_does_not_count`,
/// `super::tests::writing_flow_unit_tests::a_thread_store_counts_its_files_from_earlier_turns`,
/// `super::tests::writing_flow_unit_tests::an_unreadable_thread_store_is_never_reported_complete`.
pub fn settled(
    answer: &str,
    question: &str,
    calls: &[ToolCallRecord],
    home: &AssistantHome,
    store: &Store,
) -> String {
    if !asks_for_both(question) {
        return answer.to_string();
    }
    let (files, place) = match store {
        Store::Thread(session) => (listed(home, session), "in this thread"),
        Store::Ask(session) => (Ok(saved_here(calls, home, session)), "by this ask"),
    };
    let note = match files {
        Err(e) => {
            tracing::warn!(error = %e, "ask: the writing flow's thread files could not be read");
            format!(
                "{INCOMPLETE} this thread's files could not be read, so the article and the \
                 teaser are not confirmed as saved."
            )
        }
        Ok(files) => {
            let open = missing(&files);
            if open.is_empty() {
                return answer.to_string();
            }
            let named: Vec<String> = open.iter().map(|a| format!("the {a}")).collect();
            let verb = if named.len() == 1 { "was" } else { "were" };
            format!(
                "{INCOMPLETE} {} {verb} not saved {place}.",
                named.join(" and ")
            )
        }
    };
    tracing::warn!("ask: the writing flow ended without its article and teaser");
    let mut out = answer.to_string();
    append_note(&mut out, &note);
    out
}
