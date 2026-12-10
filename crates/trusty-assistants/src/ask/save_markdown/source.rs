//! The `source` half of `save_markdown`: a document's own text, copied.
//!
//! Why: #12832 criterion 7 — a document is exported by name and its bytes are
//! copied, never retyped. #12795 moved it here to keep `save_markdown.rs`
//! under the line cap; behavior is unchanged.
//! What: [`read_source`] finds the document and reads its file;
//! [`provenance`] prefixes the header naming where it came from.
//! Test: `super::super::tests::save_markdown_tests::a_source_export_copies_the_doc_store_file_not_the_stale_okg_copy`.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::super::okg_docs::{self, Document};
use super::super::okg_search::MAX_FILES_SCANNED;
use super::SAVE_MARKDOWN_TOOL_NAME;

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

/// The first title and the unchanged text of the document `source` names.
///
/// Why: #12832 criterion 7 — an export must hold the author's saved text,
/// and Dc4 — the model never chooses a path.
/// What: `source`, trimmed, is matched against [`okg_docs::documents`] only:
/// first by OKG path (`rel`), else by a title equal to it ignoring case. No
/// match is `Err` with the closest titles; matches standing for different
/// files are `Err` naming their OKG paths. The match's [`Document::source`]
/// (the doc store's file when it exists, else the OKG file) is read whole as
/// UTF-8 and returned byte for byte, with the first [`NOTEBOOK_LINK`] URL in
/// that text, else in the OKG record.
/// Test: `super::tests::save_markdown_tests::a_source_export_copies_the_doc_store_file_not_the_stale_okg_copy`,
/// `super::tests::save_markdown_tests::content_and_source_are_one_or_the_other`.
pub fn read_source(okg: &Path, source: &str) -> Result<Exported, String> {
    let want = source.trim();
    let docs = okg_docs::documents(okg, MAX_FILES_SCANNED);
    let mut found: Vec<&Document> = docs.iter().filter(|d| d.rel == want).collect();
    if found.is_empty() {
        let lower = want.to_lowercase();
        found = docs
            .iter()
            .filter(|d| d.titles.iter().any(|t| t.to_lowercase() == lower))
            .collect();
    }
    let doc = match found.as_slice() {
        [] => {
            let closest = okg_docs::closest_titles(want, &docs);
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
        let record = std::fs::read_to_string(okg.join(&doc.rel)).ok()?;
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
