//! Anchor extraction for the line-citation gate (#8905): what a finding quotes
//! or names, used to find the code it describes.
//!
//! Why: split from `citation_gate.rs` to keep it under the 500-SLOC cap.
//! What: [`finding_anchors`] collects quoted code (backtick snippets and
//! `[code: …]` excerpts for the finding's own file) and optional prose quotes
//! (long double-quoted spans outside backticks, #8949). #9188 E: neither an
//! identifier-shaped prose word nor a bare backtick identifier anchors
//! anything; a finding must quote the code it describes. [`ref_citations`]
//! reads the `[jira:]`/`[gh:]`/`[confluence:]` citations (#9188 D), and
//! [`is_removal_claim`] says whether a finding is about removed code (#9188 F).
//! Test: `citation_gate_tests.rs`.

use std::sync::LazyLock;

use regex::Regex;

use super::GateError;
use crate::models::Finding;
use crate::pipeline::citation_check::{
    BRACKET_CITATION_RE, CODE_CITATION_RE, MIN_SPAN_LEN, collect_delimited, line_suffix_span,
    normalize, normalize_path,
};
use crate::pipeline::citation_payload::split_backtick_spans;

/// An identifier-shaped word: `name`, `a::b::c`, optionally followed by `(`.
static IDENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*(\()?")
        .expect("identifier regex is a valid literal")
});

/// Source-file extensions that mark a backtick span as a path, not code.
const PATH_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "py", "go", "java", "kt", "rb", "md", "toml", "json",
    "yaml", "yml", "sql", "sh", "swift", "c", "h", "cpp", "cs", "php", "html", "css", "svelte",
    "vue", "lock", "txt",
];

/// Keywords too common to anchor a citation on their own.
const STOP_WORDS: &[&str] = &[
    "let",
    "mut",
    "pub",
    "self",
    "Self",
    "impl",
    "return",
    "true",
    "false",
    "None",
    "Some",
    "Err",
    "const",
    "static",
    "async",
    "await",
    "use",
    "mod",
    "struct",
    "enum",
    "match",
    "else",
    "for",
    "while",
    "loop",
    "new",
    "null",
    "nil",
    "undefined",
    "this",
    "var",
    "def",
    "function",
    "the",
    "and",
    "not",
    "void",
    "int",
    "string",
    "String",
    "bool",
    "export",
    "import",
    "from",
    "class",
];

/// What the finding quotes or names, used to find the code it describes.
#[derive(Default)]
pub(super) struct Anchors {
    /// Quoted code: non-identifier backtick spans and `[code: …]` excerpts that
    /// pass [`is_specific`]. Matched as whitespace-normalized substrings. At
    /// least one must be present; a missing one marks the finding partial (#8949).
    pub(super) snippets: Vec<String>,
    /// #8949: long double-quoted spans in the prose outside backticks. They
    /// anchor a citation when present in the file and are never required,
    /// because prose quotes English as often as it quotes code.
    pub(super) prose_quotes: Vec<String>,
}

impl Anchors {
    pub(super) fn is_empty(&self) -> bool {
        self.snippets.is_empty() && self.prose_quotes.is_empty()
    }

    /// Add quoted code. #8905 row 1: its identifiers are NOT added as a
    /// fallback, so a fabricated quote cannot verify through a real name in it.
    fn add_snippet(&mut self, snippet: String) {
        if is_specific(&snippet) && !self.snippets.contains(&snippet) {
            self.snippets.push(snippet);
        }
    }

    /// Keep one backtick span or structured quote only when it quotes code
    /// ([`quotes_code`]).
    fn add_code_span(&mut self, span: String) {
        if quotes_code(&span) {
            self.add_snippet(span);
        }
    }
}

/// Classify a span as a path, a bare identifier, or code; only code is a
/// quote. #9188 E (Architect ruling): a bare identifier such as `step_4` or
/// `run()` names code without quoting it, so it anchors nothing.
/// Test: `a_bare_identifier_quote_counts_as_no_quote`.
fn quotes_code(span: &str) -> bool {
    if span.len() < 2 || is_path_like(span) {
        return false;
    }
    let bare = span.strip_suffix("()").unwrap_or(span);
    // #11559: `nonminimal_bool` — same predicate, negation folded in.
    IDENT_RE.find(bare).is_none_or(|m| m.len() != bare.len())
}

/// #8905 row 3: a snippet anchors a citation only when it is long enough to be
/// specific, or names an identifier of 3+ characters; `?;`, `Ok(())` and a
/// lone `e` match almost anywhere.
fn is_specific(snippet: &str) -> bool {
    snippet.len() >= MIN_SPAN_LEN
        || IDENT_RE
            .find_iter(snippet)
            .map(|m| m.as_str().trim_end_matches('('))
            .any(|word| word.len() >= 3 && !STOP_WORDS.contains(&word))
}

fn is_path_like(span: &str) -> bool {
    if span.contains(char::is_whitespace) || span.contains('(') {
        return false;
    }
    let ext = span.rsplit_once('.').map(|(_, e)| e);
    span.contains('/')
        || span
            .rsplit_once(':')
            .is_some_and(|(_, n)| n.starts_with(|c: char| c.is_ascii_digit()))
        || ext.is_some_and(|e| PATH_EXTENSIONS.contains(&e))
}

/// Whether two cited paths name the same file: equal after normalization, or
/// one is a whole-segment suffix of the other.
/// #9188 H: `src/old/foo.rs` and `src/new/foo.rs` share a basename but are
/// different files; only a suffix at a `/` boundary names the same one.
pub(super) fn same_file(a: &str, b: &str) -> bool {
    let (a, b) = (normalize_path(a), normalize_path(b));
    a == b || a.ends_with(&format!("/{b}")) || b.ends_with(&format!("/{a}"))
}

/// Anchors from a finding's title, body and consequence — never its
/// suggestion, which is the proposed fix and need not be in the diff.
/// #8905 row 6: a `[code: …]` excerpt anchors only its own file, so it counts
/// here only when its locator names `f.file`.
/// #10964: a backtick span labelled as a payload, an example input or a fix
/// (`citation_payload`) is neither required nor a placing anchor.
pub(super) fn finding_anchors(f: &Finding) -> Anchors {
    collect_anchors(f, true)
}

/// The snippets that must each be in the cited file beside a placed
/// `quoted_snippet` (#9188 B).
///
/// Why: #13306 — `consequence` states an effect, and its backtick spans often
/// name code the file lacks ("`conn.close()` is never called"). Requiring them
/// withheld findings whose quote holds its cited line.
/// What: [`finding_anchors`] without the consequence's backtick spans; its
/// `[code: …]` excerpts for `f.file` stay required. The gate still places the
/// finding by its quote, so an absent quote is withheld as before.
/// Test: `a_consequence_span_absent_from_the_file_does_not_withhold_a_placed_quote`,
/// `an_absent_quote_is_withheld_whatever_the_consequence_quotes`,
/// `an_excerpt_free_bracket_does_not_require_consequence_spans`.
pub(super) fn required_anchors(f: &Finding) -> Anchors {
    collect_anchors(f, false)
}

/// [`finding_anchors`], reading the consequence's backtick spans only when
/// `consequence_spans` is set (#13306).
fn collect_anchors(f: &Finding, consequence_spans: bool) -> Anchors {
    let mut anchors = Anchors::default();
    // #10782: the structured quote is classified like a backtick span, so a
    // bare identifier or path quotes nothing (#9188 E).
    if let Some(quote) = f.quoted_snippet.as_deref() {
        anchors.add_code_span(normalize(quote));
    }
    for (field, text) in [f.description.as_str(), f.consequence.as_str()]
        .into_iter()
        .enumerate()
    {
        for caps in CODE_CITATION_RE.captures_iter(text) {
            let locator = caps.get(1).map_or("", |m| m.as_str());
            let path = locator.rsplit_once(':').map_or(locator, |(p, _)| p);
            if same_file(path, &f.file) {
                let own = bracket_anchors(caps.get(2).map_or("", |m| m.as_str()));
                own.snippets
                    .into_iter()
                    .for_each(|s| anchors.add_snippet(s));
            }
        }
        let prose = BRACKET_CITATION_RE.replace_all(text, " ");
        // #10964: a labelled payload or proposed fix is not a quote of the file.
        // #13306: field 1 is the consequence; its spans are not required.
        if field == 0 || consequence_spans {
            split_backtick_spans(f, &prose)
                .file
                .into_iter()
                .for_each(|s| anchors.add_code_span(s));
        }
        let outside_backticks: String = prose.split('`').step_by(2).collect::<Vec<_>>().join(" ");
        // #8949 fix 3: pair quotes outside backticks only, so a string literal
        // inside a code span never opens a prose quote.
        let mut quoted = Vec::new();
        collect_delimited(&outside_backticks, '"', &mut quoted);
        for q in quoted.into_iter().filter(|q| q.len() >= MIN_SPAN_LEN) {
            if is_specific(&q) && !anchors.prose_quotes.contains(&q) {
                anchors.prose_quotes.push(q);
            }
        }
        // #9188 E: identifier-shaped prose words are no longer anchors.
    }
    anchors
}

/// The anchors that place a finding on its line (#10782).
///
/// What: the structured quote alone when the finding carries one, so the
/// cited line must hold THAT code; otherwise every anchor of the finding, as
/// before #10782. A quote too short to be specific, a bare identifier or a
/// path places nothing, and the gate drops the finding as quoting no code.
/// Test: `a_quote_off_its_cited_line_is_not_held_by_another_snippet`,
/// `a_bare_identifier_quote_on_its_cited_line_places_nothing`.
pub(super) fn placing_anchors(f: &Finding, all: Anchors) -> Anchors {
    let Some(quote) = f.quoted_snippet.as_deref() else {
        return all;
    };
    let mut placing = Anchors::default();
    placing.add_code_span(normalize(quote)); // #10782: same rule as a backtick span
    placing
}

/// The first code a finding's text quotes, for a reviewer that left
/// `quoted_snippet` out (#10782).
///
/// What: the first specific backtick or `[code: …]` snippet, else the first
/// prose quote; `None` when the text quotes no code. The structured quote is
/// ignored, so this reads only `body` and `consequence`.
/// Test: `a_reply_without_the_field_takes_its_quote_from_the_body`.
pub(crate) fn text_quote(f: &Finding) -> Option<String> {
    let mut text_only = f.clone();
    text_only.quoted_snippet = None;
    let anchors = finding_anchors(&text_only);
    anchors
        .snippets
        .into_iter()
        .chain(anchors.prose_quotes)
        .next()
}

/// Whether `quote` is code specific enough to place a finding (#10782).
/// #10782: a bare identifier or path is no quote ([`quotes_code`]).
/// Test: `a_bare_identifier_quote_counts_as_no_quote`.
pub(crate) fn is_usable_quote(quote: &str) -> bool {
    let quote = normalize(quote);
    quotes_code(&quote) && is_specific(&quote)
}

/// The snippets a `[code: …]` bracket quotes after its locator. #8905 row 3:
/// single quotes are read only when there is no double-quoted excerpt, so a
/// char literal such as `b'e'` inside the excerpt is not a snippet of its own.
pub(super) fn bracket_anchors(rest: &str) -> Anchors {
    let mut out = Vec::new();
    collect_delimited(rest, '"', &mut out);
    if out.is_empty() {
        collect_delimited(rest, '\'', &mut out);
    }
    let mut anchors = Anchors::default();
    out.into_iter().for_each(|e| anchors.add_snippet(e));
    anchors
}

/// Split a `[code: …]` locator into its path and optional inclusive line span.
/// Test: `parse_locator_reads_lines_and_ranges`, `locator_span_agrees_with_parse_locator`.
pub(super) fn parse_locator(locator: &str) -> Result<(String, Option<(u32, u32)>), GateError> {
    let Some((path, suffix)) = locator.rsplit_once(':') else {
        return Ok((locator.trim().to_string(), None));
    };
    // #9188: one suffix rule, shared with `citation_check::locator_span`.
    match line_suffix_span(suffix) {
        None => Ok((locator.trim().to_string(), None)),
        Some(Err(_)) => Err(GateError::BadLocator(locator.to_string())),
        Some(Ok(span)) => Ok((path.trim().to_string(), Some(span))),
    }
}

/// A `[jira:]`/`[gh:]`/`[confluence:]` citation (#9188 D).
static REF_CITATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[(?:jira|gh|confluence):([^\]]*)\]")
        .expect("ref-citation regex is a valid literal")
});

/// The separator between a context citation's reference and its excerpt.
static REF_SEPARATOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+[—–-]+\s+").expect("ref-separator regex is a valid literal"));

/// One `[jira:]`/`[gh:]`/`[confluence:]` citation (#9188 D).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct RefCitation {
    /// The reference before the separator (`#123`, `PROJ-12`), normalized;
    /// empty when the citation names none.
    pub(super) id: String,
    /// Its double-quoted excerpts, normalized.
    pub(super) excerpts: Vec<String>,
}

/// What each context citation in a finding must resolve to (#9188 D).
///
/// What: one entry per citation, in text order: its reference, read up to
/// the first ` — ` separator or opening quote, and its double-quoted
/// excerpts. The gate requires both the reference and every excerpt.
/// Test: `a_gh_citation_absent_from_the_context_is_withheld`,
/// `a_gh_citation_with_a_bogus_id_and_a_real_excerpt_is_withheld`.
pub(super) fn ref_citations(f: &Finding) -> Vec<RefCitation> {
    let mut out = Vec::new();
    for text in [f.description.as_str(), f.consequence.as_str()] {
        for caps in REF_CITATION_RE.captures_iter(text) {
            let body = caps.get(1).map_or("", |m| m.as_str());
            let mut excerpts = Vec::new();
            collect_delimited(body, '"', &mut excerpts);
            let head = body.split('"').next().unwrap_or("");
            let token = REF_SEPARATOR_RE.split(head).next().unwrap_or("");
            out.push(RefCitation {
                id: normalize(token.trim_matches(|c: char| c == '"' || c.is_whitespace())),
                excerpts,
            });
        }
    }
    out
}

/// Words that mark a finding as being about code the change removes.
const REMOVAL_MARKERS: &[&str] = &["remov", "delet", "no longer", "dropped", "dropping"];

/// #9188 F: whether a finding is about a removal, so that a quote of removed
/// (base-only) code may anchor it. Any other finding must quote head code.
/// Test: `a_base_only_quote_does_not_verify_a_finding_about_head_code`.
pub(super) fn is_removal_claim(f: &Finding) -> bool {
    let text = format!("{} {} {}", f.kind, f.description, f.consequence).to_lowercase();
    REMOVAL_MARKERS.iter().any(|m| text.contains(m))
}
