//! Save claims that name an artifact, not a file (#12832 criterion 9).
//!
//! Why: with one file saved, "I saved the article and the teaser." passed
//! unchanged although no teaser was written; only claims naming a file name
//! were checked.
//! What: [`unsaved_artifacts`] lists each artifact a save claim names that no
//! saved file covers, for [`super::save_markdown::settle_files`] to flag.
//! The nouns and verbs `artifact_claims` checks on a turn with no write are
//! checked here too, so one save never switches that check off (#12832).
//! Test: `super::tests::save_markdown_tests::an_unnamed_artifact_claim_beside_one_save_is_flagged`,
//! `super::tests::save_markdown_tests::a_report_claimed_beside_one_save_is_flagged`.

use std::sync::LazyLock;

use regex::Regex;

use super::artifact_claims::CLAIM_NOUNS;
use super::save_markdown::{FIRST_PERSON_SAVE, PASSIVE_SAVE, SENTENCE_END};

/// A word naming a written artifact; group 1 is the singular noun.
static ARTIFACT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(article|teaser|summary|outline|synopsis|blurb|essay|chapter)s?\b")
        .expect("static regex")
});

/// #12832: a first-person "created" or "saved", the verbs of
/// `artifact_claims`' claim, with the adverbs [`FIRST_PERSON_SAVE`] admits.
static CREATED_OR_SAVED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:i|we)(?:'ve| have)?\s+(?:(?:now|just|also|already)\s+)?(?:created|saved)\b",
    )
    .expect("static regex")
});

/// What separates the objects of such a verb: `,` or `and`.
static OBJECT_SEP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i),|\band\b").expect("static regex"));

/// One object of such a verb, at the start of its [`OBJECT_SEP`] part: a
/// determiner, up to three words and a [`CLAIM_NOUNS`] noun (group 1).
static CLAIMED_OBJECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^\s*(?:the|your|a)\s+(?:[\w'-]+\s+){{0,3}}?({CLAIM_NOUNS})\b"
    ))
    .expect("static regex")
});

/// [`CLAIM_NOUNS`] that can re-describe a named artifact ("the article as a
/// file"); then they are no claim of their own.
const GENERIC: &[&str] = &["file", "document", "doc", "draft"];

/// `noun` lower case and singular: "summaries" is "summary", "canvases" is
/// "canvas".
fn singular(noun: &str) -> String {
    let lower = noun.to_ascii_lowercase();
    if let Some(stem) = lower.strip_suffix("ies") {
        return format!("{stem}y");
    }
    if let Some(stem) = lower.strip_suffix("ses") {
        return format!("{stem}s");
    }
    if lower != "canvas"
        && let Some(stem) = lower.strip_suffix('s')
    {
        return stem.to_string();
    }
    lower
}

/// The artifact nouns save claims in `text` name, lower case, first
/// occurrence order, no repeats.
///
/// What: per sentence, the text after a first-person save ("I saved …") and
/// the text before a passive save ("… has been saved") is scanned for
/// [`ARTIFACT`]s; an artifact only mentioned elsewhere is no claim. #12832:
/// each [`CLAIMED_OBJECT`] after a [`CREATED_OR_SAVED`] is a claim too,
/// except a [`GENERIC`] noun after an [`ARTIFACT`] in the same object.
fn claimed_artifacts(text: &str) -> Vec<String> {
    let mut nouns: Vec<String> = Vec::new();
    for sentence in SENTENCE_END.split(text) {
        let after = FIRST_PERSON_SAVE
            .find_iter(sentence)
            .map(|m| &sentence[m.end()..]);
        let before = PASSIVE_SAVE
            .find_iter(sentence)
            .map(|m| &sentence[..m.start()]);
        for span in after.chain(before) {
            for noun in ARTIFACT.captures_iter(span).filter_map(|c| c.get(1)) {
                let noun = noun.as_str().to_ascii_lowercase();
                if !nouns.contains(&noun) {
                    nouns.push(noun);
                }
            }
        }
        // #12832: main's claim verbs and nouns guard a turn that saved a file too.
        for verb in CREATED_OR_SAVED.find_iter(sentence) {
            for object in OBJECT_SEP.split(&sentence[verb.end()..]) {
                let Some(found) = CLAIMED_OBJECT.captures(object).and_then(|c| c.get(1)) else {
                    continue;
                };
                let noun = singular(found.as_str());
                // #12832: a generic noun counts as its own claim unless it
                // re-describes a named artifact ("the article as a file").
                let redescribes =
                    GENERIC.contains(&noun.as_str()) && ARTIFACT.is_match(&object[..found.start()]);
                if !redescribes && !nouns.contains(&noun) {
                    nouns.push(noun);
                }
            }
        }
    }
    nouns
}

/// Each artifact a save claim in `text` names that this turn did not save.
///
/// Why: #12832 criterion 9 — a reply never claims an artifact that was not
/// written, named by file or not.
/// What: a claimed noun is covered when a `saved` file name or a `reported`
/// (already flagged) file name contains it. A saved file no claimed noun
/// matches may stand for one uncovered noun, in claim order, so a file titled
/// without the word ("blue-shelf.md" for the article) is no false flag. The
/// nouns left over are returned.
/// Test: `super::tests::save_markdown_tests::an_unnamed_artifact_claim_beside_one_save_is_flagged`,
/// `super::tests::save_markdown_tests::an_unnamed_artifact_claim_beside_a_failed_save_is_flagged`,
/// `super::tests::save_markdown_tests::a_claim_of_only_the_saved_artifact_is_unchanged`,
/// `super::tests::save_markdown_tests::a_report_claimed_beside_one_save_is_flagged`,
/// `super::tests::save_markdown_tests::a_canvas_created_beside_one_save_is_flagged`,
/// `super::tests::save_markdown_tests::claims_of_saved_artifacts_by_main_nouns_are_not_flagged`,
/// `super::tests::save_markdown_tests::a_draft_or_document_claimed_beside_one_save_is_flagged`,
/// `super::tests::save_markdown_tests::generic_claims_are_counted_against_the_saved_files`.
pub(super) fn unsaved_artifacts(text: &str, saved: &[String], reported: &[String]) -> Vec<String> {
    let nouns = claimed_artifacts(text);
    let covers = |file: &String, noun: &String| file.to_ascii_lowercase().contains(noun.as_str());
    let mut spare = saved
        .iter()
        .filter(|file| !nouns.iter().any(|noun| covers(file, noun)))
        .count();
    nouns
        .into_iter()
        .filter(|noun| {
            if saved.iter().chain(reported).any(|file| covers(file, noun)) {
                return false;
            }
            if spare > 0 {
                spare -= 1;
                return false;
            }
            true
        })
        .collect()
}
