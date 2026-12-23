//! The `source` half of `save_markdown`: a document's own text, copied; and
//! the check that `content` does not retype an existing document.
//!
//! Why: #12832 criterion 7 — a document is exported by name and its bytes are
//! copied, never retyped. #12795 moved it here to keep `save_markdown.rs`
//! under the line cap; behavior is unchanged.
//! What: [`found`] reads the documents a save is checked against from the
//! assistant's own index (#13620: never a walk); [`read_source`] finds the
//! document and reads its file; [`provenance`] prefixes the header naming
//! where it came from; [`retyped_document`] names the document `content`
//! retypes.
//! Test: `super::super::tests::save_markdown_tests::a_source_export_copies_the_doc_store_file_not_the_stale_okg_copy`.

use std::sync::LazyLock;

use regex::Regex;

use super::super::live_state::ToolCallRecord;
use super::super::okg_docs::{self, Document, normalize};
use super::super::okg_index::{OkgIndex, Refused};
use super::super::okg_search::OKG_SEARCH_TOOL_NAME;
use super::{Body, SAVE_MARKDOWN_TOOL_NAME};

/// A markdown link labelled `Notebook`; group 1 is its URL.
static NOTEBOOK_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[\s*notebook[^\]]*\]\((https?://[^)\s]+)\)").expect("static regex")
});

/// A document copied for a `source` save.
pub struct Exported {
    /// The document's first title.
    pub heading: Option<String>,
    /// Its OKG path.
    pub rel: String,
    /// The Notebook link in its text or its OKG record, if any.
    pub notebook: Option<String>,
    /// Its source file's text, unchanged.
    pub text: String,
}

/// The documents one save is checked against, and why there are none when
/// the search was refused (#13620).
#[derive(Debug, Default)]
pub struct Found {
    /// The documents the search returned, in path order.
    pub docs: Vec<Document>,
    /// The refusal, when the index could not be searched.
    pub refused: Option<Refused>,
}

/// The documents a save of `body` under `title` is checked against.
///
/// Why: #13620 — a save checked its body against a walk over every OKG
/// file; it now asks the assistant's own index, before the blocking write.
/// What: for `content`, a search for its `title` and first heading (none:
/// no search); for `source`, a search for the source text. A refused search
/// is logged and kept in [`Found::refused`]; the save then skips the check
/// (`content`) or says documents could not be searched (`source` by title).
/// Test: `super::super::tests::save_markdown_tests::inline_content_for_a_known_document_is_refused`.
pub(super) async fn found(index: &OkgIndex, body: &Body, title: Option<&str>) -> Found {
    let query = match body {
        Body::Content(content) => names(title, content).join(" "),
        Body::Source(source) => source.trim().to_string(),
    };
    if query.is_empty() {
        return Found::default();
    }
    match index.documents_for(&query).await {
        Ok(docs) => Found {
            docs,
            refused: None,
        },
        Err(e) => {
            tracing::warn!(error = %e, "ask: {SAVE_MARKDOWN_TOOL_NAME} document check skipped");
            Found {
                docs: Vec::new(),
                refused: Some(e),
            }
        }
    }
}

/// The first title and the unchanged text of the document `source` names.
///
/// Why: #12832 criterion 7 — an export must hold the author's saved text,
/// and Dc4 — the model never chooses a path.
/// What: `source`, trimmed, is first read as an OKG path
/// ([`OkgIndex::document_at`]: one head read, #13620), else matched against
/// `found`'s documents by OKG path (`rel`), else by a title equal to it
/// ignoring case. No match is `Err` with the closest titles, or the refusal
/// when the search was refused; matches standing for different files are
/// `Err` naming their OKG paths. The match's [`Document::source`] (the doc
/// store's file when it exists, else the OKG file) is read whole as UTF-8
/// and returned byte for byte, with the first [`NOTEBOOK_LINK`] URL in that
/// text, else in the OKG record.
/// Test: `super::tests::save_markdown_tests::a_source_export_copies_the_doc_store_file_not_the_stale_okg_copy`,
/// `super::tests::save_markdown_tests::content_and_source_are_one_or_the_other`.
pub fn read_source(index: &OkgIndex, found: &Found, source: &str) -> Result<Exported, String> {
    let want = source.trim();
    let direct = index.document_at(want);
    let docs = &found.docs;
    let mut matched: Vec<&Document> = match &direct {
        Some(doc) => vec![doc],
        None => docs.iter().filter(|d| d.rel == want).collect(),
    };
    if matched.is_empty() {
        let lower = want.to_lowercase();
        matched = docs
            .iter()
            .filter(|d| d.titles.iter().any(|t| t.to_lowercase() == lower))
            .collect();
    }
    let doc = match matched.as_slice() {
        [] => {
            if let Some(refused) = &found.refused {
                return Err(format!(
                    "{refused}; give an OKG path exactly as `okg_search` shows it"
                ));
            }
            let closest = okg_docs::closest_titles(want, docs);
            let hint = if closest.is_empty() {
                String::new()
            } else {
                format!("; closest titles: {}", closest.join(", "))
            };
            return Err(format!(
                "no document is titled or at `{want}`{hint}. Give a title or OKG path exactly as \
                 `okg_search` shows it"
            ));
        }
        [first, rest @ ..] if rest.iter().all(|d| d.source == first.source) => *first,
        many => {
            let rels: Vec<&str> = many.iter().map(|d| d.rel.as_str()).collect();
            return Err(format!(
                "`{want}` names several documents ({}); give one OKG path",
                rels.join(", ")
            ));
        }
    };
    let text = std::fs::read_to_string(&doc.source)
        .map_err(|e| format!("the document `{}` could not be read as text: {e}", doc.rel))?;
    tracing::info!(document = %doc.rel, bytes = text.len(), "ask: {SAVE_MARKDOWN_TOOL_NAME} copies a document");
    let link = |t: &str| NOTEBOOK_LINK.captures(t).map(|c| c[1].to_string());
    let notebook = link(&text).or_else(|| {
        let record = std::fs::read_to_string(index.okg().join(&doc.rel)).ok()?;
        link(&record)
    });
    Ok(Exported {
        heading: doc.titles.first().cloned(),
        rel: doc.rel.clone(),
        notebook,
        text,
    })
}

/// `exported`'s text after a short header naming its OKG path and Notebook
/// link (#12832 crit 7: the saved file keeps where it came from).
/// Test: `super::tests::save_markdown_tests::a_source_export_copies_the_doc_store_file_not_the_stale_okg_copy`.
pub fn provenance(exported: &Exported) -> String {
    let notebook = exported
        .notebook
        .as_deref()
        .map_or_else(String::new, |url| format!(" Notebook: <{url}>"));
    format!(
        "> Exported unchanged from OKG `{}`.{notebook}\n\n{}",
        exported.rel, exported.text
    )
}

/// The first `#` heading of `content`, without its `#`s.
fn first_heading(content: &str) -> Option<&str> {
    content
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('#'))
        .map(|l| l.trim_start_matches('#').trim())
}

/// `title` and the first heading of `content`, each [`normalize`]d, empty
/// ones left out.
fn names(title: Option<&str>, content: &str) -> Vec<String> {
    [title, first_heading(content)]
        .into_iter()
        .flatten()
        .map(normalize)
        .filter(|n| !n.is_empty())
        .collect()
}

/// The title of the existing document a `content` save with `title` retypes.
///
/// Why: #12832 crit 7 (owner UAT at 6c575d4cf9) — on the natural prompt the
/// model passed invented `content` for an existing document, so the saved
/// file held neither its text nor its source.
/// What: the `title` and the first heading of `content`, each [`normalize`]d,
/// name a document when one equals any title in `docs` (#13620: the
/// documents [`found`] returned), or holds, as whole words, a title of two
/// or more words of a document a successful `okg_search` (or other `okg`
/// tool) call of this ask returned a `rel:` line for. Returns that
/// document's first title; `None` otherwise.
/// Test: `super::tests::save_markdown_tests::inline_content_for_a_known_document_is_refused`.
pub fn retyped_document(
    docs: &[Document],
    title: Option<&str>,
    content: &str,
    calls: &[ToolCallRecord],
) -> Option<String> {
    let names = names(title, content);
    if names.is_empty() {
        return None;
    }
    let first = |d: &Document| d.titles.first().cloned();
    if let Some(doc) = docs
        .iter()
        .find(|d| d.titles.iter().any(|t| names.contains(&normalize(t))))
    {
        return first(doc);
    }
    let read = |d: &Document| {
        let line = format!("{}:", d.rel);
        calls.iter().any(|c| {
            c.ok && (c.name == OKG_SEARCH_TOOL_NAME || c.name.contains("okg"))
                && c.text.contains(&line)
        })
    };
    let holds = |t: &String| {
        let t = normalize(t);
        t.contains(' ')
            && names
                .iter()
                .any(|n| format!(" {n} ").contains(&format!(" {t} ")))
    };
    docs.iter()
        .find(|d| read(d) && d.titles.iter().any(holds))
        .and_then(first)
}
