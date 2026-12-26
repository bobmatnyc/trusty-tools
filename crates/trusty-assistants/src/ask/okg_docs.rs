//! Query terms and document titles over one instance's OKG (#12832).
//!
//! Why: a manuscript asked for by its title was found by chance. `okg_search`
//! matched the whole query as one line substring, and an ingested file's
//! front matter carries `title: <file stem>`, so the real title, the
//! document's heading, was not a title anywhere.
//! What:
//! - [`terms`] and [`has_term`]: a query's words, and whether a lower-cased
//!   text holds one at the start of a word.
//! - [`Document`] and [`documents_of`]: each given OKG file with front
//!   matter, its titles (first `# ` heading, then the front matter `title`)
//!   and its source file: the registered doc store's file named by
//!   `source_path` when it exists, else the OKG file itself ([`Sources`]).
//!   #13620: the files come from a search of the assistant's own index
//!   (`super::okg_index`), never from a walk.
//! - [`closest_titles`], [`named_title`] and [`editor_link`].
//! - [`requested_title`] and [`title_match`]: an explicit by-title request
//!   and the document with exactly that title (#12832 item 11).
//! - [`same_title`]: every document an equal title leaves open, and
//!   [`opens_title`]: a request to open the document of a title (#14319).
//!
//! It reads only; it never writes, spawns, connects or walks a folder.
//! Test: `super::tests::writing_unit_tests`.

use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use regex::{Match, Regex};
use trusty_okf::build::registry::{Locator, SourceRegistry};

/// Bytes read from the top of a file for its front matter and heading.
const HEAD_BYTES: usize = 16 * 1024;

/// Most closest titles [`closest_titles`] returns.
pub const MAX_CLOSEST: usize = 3;

/// The editor route that opens a file by its absolute path (prototype chat,
/// `GET /api/docs/locate`).
pub const EDITOR_ROUTE: &str = "/docs?file=";

/// The words of `query`: lower-cased, split on whitespace, with leading and
/// trailing punctuation trimmed; empty words dropped, repeats kept once.
/// Test: `super::tests::writing_unit_tests::terms_trim_punctuation_and_repeats`.
pub fn terms(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in query.to_lowercase().split_whitespace() {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        if !word.is_empty() && !out.iter().any(|w| w == word) {
            out.push(word.to_string());
        }
    }
    out
}

/// Whether the lower-cased `text` holds `term` where a word starts: no
/// letter or digit just before it, so `catch` matches `catch-up` and
/// `noon` does not match `afternoon`.
/// Test: `super::tests::writing_unit_tests::a_term_matches_only_at_a_word_start`.
pub fn has_term(text: &str, term: &str) -> bool {
    term_starts(text, term).next().is_some()
}

/// Every byte offset where the [`has_term`] rule finds `term` (#14392).
/// Test: `super::tests::writing_unit_tests::a_term_matches_only_at_a_word_start`.
pub(crate) fn term_starts<'a>(text: &'a str, term: &'a str) -> impl Iterator<Item = usize> + 'a {
    text.match_indices(term).map(|(i, _)| i).filter(move |&i| {
        !text[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    })
}

/// One OKG file that carries front matter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The path under the OKG, `/`-separated.
    pub rel: String,
    /// Its titles: the first `# ` heading, then the front matter `title`.
    pub titles: Vec<String>,
    /// The file to open: the doc store's source file, else the OKG file.
    pub source: PathBuf,
}

impl Document {
    /// The first title holding every term of `terms`, if any.
    pub fn title_with(&self, terms: &[String]) -> Option<&str> {
        self.titles
            .iter()
            .find(|t| {
                let lower = t.to_lowercase();
                !terms.is_empty() && terms.iter().all(|w| has_term(&lower, w))
            })
            .map(String::as_str)
    }
}

/// The titles and source fields at the top of one file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Head {
    /// First `# ` heading, then the front matter `title`, without repeats.
    pub titles: Vec<String>,
    /// The front matter `source_id`.
    pub source_id: Option<String>,
    /// The front matter `source_path`.
    pub source_path: Option<String>,
}

/// The front matter and first heading of `text`; `None` without front matter.
///
/// What: front matter is `---` on line 1 to the next `---` or `...`, read as
/// YAML; a block that is not a YAML mapping yields no fields. The heading is
/// the first line of the body starting `# `, with closing `#`s trimmed.
/// Test: `super::tests::writing_unit_tests::the_heading_is_the_first_title`.
pub fn parse_head(text: &str) -> Option<Head> {
    let rest = text.strip_prefix("---\n")?;
    let mut yaml = String::new();
    let mut body = None;
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        at += line.len();
        let bare = line.trim_end();
        if bare == "---" || bare == "..." {
            body = Some(&rest[at..]);
            break;
        }
        yaml.push_str(line);
    }
    let body = body?;
    let fields: serde_yaml::Mapping = serde_yaml::from_str(&yaml).unwrap_or_default();
    let field = |key: &str| {
        fields
            .get(key)
            .and_then(serde_yaml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let mut titles = Vec::new();
    let heading = body
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|h| h.trim().trim_end_matches('#').trim().to_string())
        .filter(|h| !h.is_empty());
    titles.extend(heading);
    if let Some(title) = field("title")
        && !titles.contains(&title)
    {
        titles.push(title);
    }
    Some(Head {
        titles,
        source_id: field("source_id"),
        source_path: field("source_path"),
    })
}

/// The OKG's source registry, read once, for [`Sources::source_of`].
pub struct Sources {
    okg: PathBuf,
    registry: Option<SourceRegistry>,
}

impl Sources {
    /// Read `<okg>/_sources/registry.toml`. An unreadable registry is logged
    /// and leaves every document at its OKG file.
    pub fn load(okg: &Path) -> Self {
        let registry = match SourceRegistry::load(okg) {
            Ok(registry) => Some(registry),
            Err(e) => {
                tracing::warn!(error = %e, "ask: OKG source registry unreadable; documents point at their OKG files");
                None
            }
        };
        Self {
            okg: okg.to_path_buf(),
            registry,
        }
    }

    /// The file a document with `head` at `okg_file` stands for.
    ///
    /// What: the doc store directory registered for `source_id`, joined with
    /// a relative `source_path` holding no `..`, when that file exists; in
    /// every other case `okg_file`, which exists. Never a path that was not
    /// checked.
    /// Test: `super::tests::writing_unit_tests::a_document_points_at_its_source_file`,
    /// `super::tests::writing_unit_tests::an_unreadable_registry_points_at_the_okg_file`.
    pub fn source_of(&self, head: &Head, okg_file: &Path) -> PathBuf {
        let found = (|| {
            let spec = self.registry.as_ref()?.get(head.source_id.as_deref()?)?;
            let Locator::DocStore { path, .. } = &spec.locator else {
                return None;
            };
            let rel = Path::new(head.source_path.as_deref()?);
            let plain = rel.components().all(|c| matches!(c, Component::Normal(_)));
            let file = self.okg.join(path).join(rel);
            (plain && file.is_file()).then_some(file)
        })();
        found.unwrap_or_else(|| okg_file.to_path_buf())
    }
}

/// The first [`HEAD_BYTES`] of `path` as text, cut back to a char boundary.
fn read_head(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = Vec::with_capacity(HEAD_BYTES);
    std::fs::File::open(path)?
        .take(HEAD_BYTES as u64)
        .read_to_end(&mut bytes)?;
    Ok(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => {
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).unwrap_or_default()
        }
    })
}

/// The documents among `files`, absolute paths under `okg`, in that order,
/// and how many could not be read.
///
/// Why: #13620 — a walk over every OKG file cost 27-111 s per ask; the files
/// now come from search hits.
/// What: one head read ([`HEAD_BYTES`]) per markdown file; a file gone from
/// disk is dropped, any other unreadable file is skipped and counted (a
/// title may be missing, so `source_labels` leaves the answer alone), and a
/// file with no front matter or title is no document.
/// Test: `super::tests::writing_unit_tests::a_document_points_at_its_source_file`,
/// `super::tests::okg_index_tests::an_ordinary_ask_and_a_title_ask_walk_nothing`.
pub fn documents_of(okg: &Path, files: &[PathBuf]) -> (Vec<Document>, usize) {
    let sources = Sources::load(okg);
    let mut out = Vec::new();
    let mut skipped = 0;
    for path in files {
        let markdown = path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x == "md" || x == "markdown");
        if !markdown {
            continue;
        }
        super::okg_index::note(okg, super::okg_index::Probe::HeadRead);
        let text = match read_head(path) {
            Ok(text) => text,
            // #13620 condition A: an index can outlive a deleted file.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        let Some(head) = parse_head(&text).filter(|h| !h.titles.is_empty()) else {
            continue;
        };
        out.push(Document {
            rel: rel_path(okg, path),
            source: sources.source_of(&head, path),
            titles: head.titles,
        });
    }
    if skipped > 0 {
        tracing::debug!(skipped, "ask: OKG files unreadable for titles");
    }
    (out, skipped)
}

/// `path` under `root`, `/`-separated.
pub fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Lower-cased letters and digits of `s`, every other run one space.
// #12860: shared with `source_labels`, which matches labels by these words.
pub fn normalize(s: &str) -> String {
    let spaced: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The character trigrams of ` <normalized s> `.
fn trigrams(s: &str) -> std::collections::BTreeSet<Vec<char>> {
    let padded: Vec<char> = format!(" {} ", normalize(s)).chars().collect();
    padded.windows(3).map(<[char]>::to_vec).collect()
}

/// Up to [`MAX_CLOSEST`] titles nearest `query` by shared character
/// trigrams (Jaccard), best first, ties in document order; titles sharing
/// none are left out.
/// Test: `super::tests::writing_unit_tests::closest_titles_rank_by_shared_trigrams`.
pub fn closest_titles(query: &str, docs: &[Document]) -> Vec<String> {
    let want = trigrams(query);
    let mut scored: Vec<(f64, usize, &str)> = Vec::new();
    for (i, title) in docs.iter().flat_map(|d| d.titles.iter()).enumerate() {
        let have = trigrams(title);
        let shared = want.intersection(&have).count();
        if shared > 0 && !scored.iter().any(|(_, _, t)| *t == title) {
            let union = want.union(&have).count().max(1);
            scored.push((shared as f64 / union as f64, i, title));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(MAX_CLOSEST)
        .map(|(_, _, t)| t.to_string())
        .collect()
}

/// The document whose title `question` holds as whole words, and that
/// title; the longest such title wins. Titles of one word are skipped: a
/// file-stem title (`draft`, `notes`) is an ordinary word in a question.
/// Test: `super::tests::writing_unit_tests::a_question_names_a_title_by_its_words`.
pub fn named_title<'a>(question: &str, docs: &'a [Document]) -> Option<(&'a Document, &'a str)> {
    let question = format!(" {} ", normalize(question));
    docs.iter()
        .flat_map(|d| d.titles.iter().map(move |t| (d, t.as_str())))
        .filter(|(_, t)| {
            let title = normalize(t);
            title.contains(' ') && question.contains(&format!(" {title} "))
        })
        .max_by_key(|(_, t)| normalize(t).len())
}

/// #12832 item 11: `by title:` and the rest of its line (group 1), with the
/// double-quoted text it starts with, if any (group 2). #14319: unquoted,
/// [`written_title`] ends the title.
static BY_TITLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bby\s+title\s*:\s*(["“]([^"”\n]+)["”][^\n]*|[^\n]+)"#).expect("static regex")
});

/// #14319: a mark that can end an unquoted `by title:` title.
static TITLE_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.!?](?:\s|$)").expect("static regex"));

/// The title at the start of `line`, by its writing alone.
///
/// Why: #14319 — "Dr. Smith Notes" was cut to "Dr", and the reply said that
/// "Dr" was not found.
/// What: the title ends at the first [`TITLE_END`], unless the text goes on
/// past it: the mark follows a single word or one of up to three letters
/// (`Vol.`, `Notes of Dr.`), and the next piece is no new sentence, since it
/// starts with a digit or lowercase letter or has no lowercase word.
/// Test: `super::tests::writing_unit_tests::a_by_title_title_ends_where_the_next_sentence_starts`.
fn written_title(line: &str) -> &str {
    let mut from = 0;
    for end in TITLE_END.find_iter(line) {
        let mut piece = line[from..end.start()].split_whitespace();
        let short = match (piece.next(), piece.next_back()) {
            (_, Some(last)) => last.chars().count() <= 3,
            _ => true,
        };
        let next = TITLE_END.split(&line[end.end()..]).next().unwrap_or("");
        let lower = |word: &str| word.starts_with(char::is_lowercase);
        let goes_on = next
            .trim_start()
            .starts_with(|c: char| c.is_lowercase() || c.is_numeric())
            || !next.trim().is_empty() && !next.split_whitespace().any(lower);
        if !(short && goes_on) {
            return &line[..end.start()];
        }
        from = end.end();
    }
    line
}

/// #12832 item 11: a document noun after `the|my|our`, then `titled`,
/// `called` or `named`, then a title in double quotes (group 2).
/// #13415: group 1 is up to three words before the noun, on its line; a word
/// holds letters, digits and hyphens, so a possessive (`my friend's draft`)
/// or any other mark is no match.
static TITLED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?:the|my|our)\s+((?:[\p{L}\p{N}-]+[^\S\n]+){0,3})(?:draft|document|doc|manuscript|article|file)\s+(?:titled|called|named)\s+["“]([^"”\n]+)["”]"#,
    )
    .expect("static regex")
});

/// #13415: `saved`, and the words that may stand beside it before the noun,
/// lowercase. Any other word (`Google`, `attached`, `next`) keeps the model's
/// answer, as before #13415.
const OWN_SAVED: &[&str] = &[
    "saved",
    "unfinished",
    "half-finished",
    "old",
    "recent",
    "latest",
    "newest",
    "most",
];

/// #13415: a verb that asks for work on a document, anywhere in the text
/// before the noun: write, draft, create, plan and their like, and the verbs
/// `source_lookup::builds_or_revises` knows only in imperative position. A
/// past form (`wrote`, `edited`) asks for nothing and is not here.
static ASKS_FOR_WORK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:(?:writ|rewrit|creat|compos|prepar|mak|outlin|generat|produc|us|summari[sz]",
        r"|revis|condens|rephras|improv|updat|chang|continu)(?:e|ing)",
        r"|(?:draft|redraft|plann?|build|develop|start|beginn?|turn|rework|edit|shorten",
        r"|lengthen|expand|tighten|trimm?|cutt?|simplify|polish|proofread|reword|fix",
        r"|finish)(?:ing)?)\b",
    ))
    .expect("static regex")
});

/// The title of the first [`TITLED`] match with no word before the noun, or
/// with only [`OWN_SAVED`] words, one of them `saved`, and no request for
/// work before it.
///
/// What: without `saved` the document can be outside the OKG (`my latest
/// article titled …`). A match that does not fit is passed over and the
/// search goes on after its determiner, so the inner `the draft titled …` of
/// `the link to the draft titled …` is still found. With no word before the
/// noun the match counts as it did before #13415, whatever stands before it.
/// Test: `super::tests::writing_unit_tests::modifier_words_before_the_noun_name_the_same_title`,
/// `super::tests::writing_unit_tests::a_document_from_another_place_is_no_lookup`,
/// `super::tests::writing_unit_tests::a_sentence_that_only_mentions_a_draft_names_no_title`,
/// `super::tests::writing_unit_tests::a_document_that_does_not_exist_yet_is_no_lookup`,
/// `super::tests::writing_unit_tests::a_request_for_work_before_the_noun_is_no_lookup`.
fn titled_in(question: &str) -> Option<Match<'_>> {
    let mut from = 0;
    while let Some(found) = TITLED.captures_at(question, from) {
        let words = found.get(1)?;
        let known = |w: &str| OWN_SAVED.contains(&w.to_lowercase().as_str());
        let is_saved = |w: &str| w.eq_ignore_ascii_case("saved");
        let mut slot = words.as_str().split_whitespace();
        let fits = slot.clone().any(is_saved)
            && slot.all(known)
            && !ASKS_FOR_WORK.is_match(&question[..words.end()]);
        if words.is_empty() || fits {
            return found.get(2);
        }
        // #13415: past the determiner, so every pass moves forward.
        from = words.start();
    }
    None
}

/// The title an explicit by-title request names, or `None`.
///
/// Why: #12832 item 11 — a lookup naming a draft by title gets that draft
/// or a not-found reply, never the model's generic no-access reply. A
/// question this matches is a lookup only without a build or revise verb:
/// `writing::lookup_title` decides that, not this function.
/// What: two forms, case-insensitive, the first in this order:
/// `by title:` then the title in double quotes, or up to the line's end or the
/// next sentence ([`written_title`], so the second sentence of "by title: Noon
/// Lantern. Give me the link." is not part of it); or `the|my|our`, up to
/// three `OWN_SAVED` words, one of them `saved` (#13415, `titled_in`), one of
/// `draft|document|doc|manuscript|article|file`, one of
/// `titled|called|named`, and a title in straight or curly double quotes,
/// which ends at the closing quote. Any other question is `None`: `by title` with no colon,
/// `titled` after another noun or without quotes, an empty title.
/// Test: `super::tests::writing_unit_tests::modifier_words_before_the_noun_name_the_same_title`,
/// `super::tests::writing_tests::a_by_title_request_for_a_missing_title_says_not_found`,
/// `super::tests::writing_tests::a_titled_request_for_a_missing_title_says_not_found`,
/// `super::tests::writing_tests::a_title_in_another_sense_gets_no_by_title_reply`.
pub fn requested_title(question: &str) -> Option<String> {
    let found = BY_TITLE
        .captures(question)
        .and_then(|c| match c.get(2) {
            Some(quoted) => Some(quoted.as_str()),
            None => c.get(1).map(|line| written_title(line.as_str())),
        })
        .or_else(|| titled_in(question).map(|found| found.as_str()))?;
    let title = found.trim();
    let title = title
        .trim_matches(|c: char| matches!(c, '"' | '“' | '”'))
        .trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// The line after `by title:` cut at its first [`TITLE_END`], quotes and all.
///
/// Why: #14319 — "Lantern. Thanks" can be the title "Lantern" and a word of
/// thanks: `writing` searches for both, and a saved file of either will do.
/// Test: `super::tests::okg_index_tests::a_saved_file_read_for_a_cut_title_keeps_the_answer`,
/// `super::tests::writing_tests::words_after_a_title_do_not_crowd_it_out_of_the_search`.
pub fn cut_title(question: &str) -> Option<&str> {
    let line = BY_TITLE.captures(question)?.get(1)?.as_str();
    TITLE_END.split(line).next().map(str::trim)
}

/// The first document with a title equal to `title` once both are [`normalize`]d,
/// and that title; a one-word title counts (#12832 item 11, Architect
/// ruling: only on the explicit by-title form, [`asked_title`]).
/// Test: `super::tests::writing_tests::a_one_word_title_is_looked_up_only_on_the_by_title_form`.
pub fn title_match<'a>(title: &str, docs: &'a [Document]) -> Option<(&'a Document, &'a str)> {
    let want = normalize(title);
    docs.iter()
        .flat_map(|d| d.titles.iter().map(move |t| (d, t.as_str())))
        .find(|(_, t)| !want.is_empty() && normalize(t) == want)
}

/// [`title_match`] for a by-title request, with the end of the title settled by
/// the titles there are.
///
/// Why: #14319 — the writing alone does not tell where "What now? The Long Road"
/// ends.
/// What: the longest title of `docs` that is `asked` ([`requested_title`]) or
/// that the line after `by title:` holds up to a sentence end
/// ([`sentence_of`]). Quotes at its start can stand round a part of the title
/// (`"Noon" Lantern`), never round more than it. A `;` ends no title, so "Noon;
/// Lantern" is not "Noon".
/// Test: `super::tests::writing_tests::a_by_title_request_takes_a_title_with_a_mark_whole`,
/// `super::tests::writing_tests::a_sentence_after_a_by_title_title_is_no_part_of_it`,
/// `super::tests::writing_tests::quotes_round_a_part_of_a_title_do_not_end_it`.
pub fn asked_title<'a>(
    asked: &str,
    question: &str,
    docs: &'a [Document],
) -> Option<(&'a Document, &'a str)> {
    let (line, quoted) = BY_TITLE
        .captures(question)
        .and_then(|c| {
            let line = c.get(1)?;
            let quoted = c.get(2).map_or(0, |quoted| quoted.end() - line.start());
            Some((line.as_str(), quoted))
        })
        .unwrap_or_default();
    let want = normalize(asked);
    let title = docs
        .iter()
        .flat_map(|doc| &doc.titles)
        .filter(|title| {
            let held = sentence_of(line, title);
            let words = normalize(title);
            let ends = held.len() > quoted && !line[held.len()..].starts_with(';');
            words == want || ends && words == normalize(held)
        })
        .max_by_key(|title| normalize(title).len())?;
    title_match(title, docs)
}

/// The documents of `docs` titled `title` (compared [`normalize`]d), one per
/// source file, less those `question` rules out.
///
/// Why: #14319 — the first of several equal titles was taken silently.
/// What: a source path or exact OKG path in `question` picks its document, so
/// a path from the list settles the tie, and `noon.md` is the document in the
/// top folder, not `a/noon.md`. A path inside a longer one of the list
/// (`Copy of noon.md`) does not count. Two exact paths leave both; a bare
/// `noon.md` also leaves the file of that name in a folder `question` names: a
/// wrong pick is worse than a second question. With no exact path the longest
/// file name or end of a path picks, and one that two folders share does not.
/// Test: `super::tests::writing_unit_tests::equal_titles_stay_open_until_a_path_picks_one`,
/// `super::tests::writing_unit_tests::an_exact_path_counts_more_than_a_file_name`,
/// `super::tests::writing_unit_tests::a_named_folder_keeps_the_tie_open`,
/// `super::tests::writing_unit_tests::a_path_inside_a_longer_one_does_not_count`.
pub fn same_title<'a>(title: &str, question: &str, docs: &'a [Document]) -> Vec<&'a Document> {
    let want = normalize(title);
    let mut out: Vec<&Document> = Vec::new();
    for doc in docs {
        if doc.titles.iter().any(|t| normalize(t) == want)
            && !out.iter().any(|d| d.source == doc.source)
        {
            out.push(doc);
        }
    }
    // Every place where `question` holds a path or file name of one of them.
    let at = |path: &str| -> Vec<Range<usize>> {
        let found = question.match_indices(path);
        found.map(|(at, _)| at..at + path.len()).collect()
    };
    let source = |doc: &Document| doc.source.display().to_string();
    let file = |doc: &Document| {
        let file = doc.source.file_name().unwrap_or_default();
        file.to_string_lossy().into_owned()
    };
    let spans: Vec<Range<usize>> = out
        .iter()
        .flat_map(|doc| [at(&source(doc)), at(&doc.rel), at(&file(doc))])
        .flatten()
        .collect();
    // `noon.md` inside `Copy of noon.md` is the copy's name, not this path.
    let whole = |span: &Range<usize>| {
        !spans
            .iter()
            .any(|s| s.start <= span.start && span.end <= s.end && s.len() > span.len())
    };
    // The end of a longer path or name (`b/noon.md`) is not this OKG path.
    let in_name = |c: char| c.is_alphanumeric() || "._-".contains(c);
    let exact: Vec<&Document> = out
        .iter()
        .copied()
        .filter(|doc| {
            at(&source(doc)).iter().any(whole)
                || at(&doc.rel).iter().any(|span| {
                    let before = &question[..span.start];
                    whole(span) && !before.ends_with('/') && !before.ends_with(in_name)
                })
        })
        .collect();
    if exact.is_empty() {
        // The longest file name or OKG path, also at the end of a longer path
        // (`./a/noon.md`), picks.
        let held = |doc: &Document| {
            let ends_path = |span: &Range<usize>| !question[..span.start].ends_with(in_name);
            let rel = at(&doc.rel).iter().any(ends_path);
            let rel = if rel { doc.rel.len() } else { 0 };
            let file = file(doc);
            rel.max(if question.contains(&file) {
                file.len()
            } else {
                0
            })
        };
        let best = out.iter().map(|d| held(d)).max().unwrap_or(0);
        out.retain(|d| held(d) == best);
        return out;
    }
    // A bare file name leaves open the file of that name in a named folder.
    let bare = match exact.as_slice() {
        [doc] if !doc.rel.contains('/') && at(&source(doc)).is_empty() => Some(*doc),
        _ => None,
    };
    let named = |doc: &Document| {
        bare.is_some_and(|bare| {
            let rest = normalize(&question.replace(bare.rel.as_str(), " "));
            let rest = format!(" {rest} ").replace(&format!(" {want} "), " | ");
            let own = folders(bare);
            file(doc) == bare.rel
                && folders(doc)
                    .iter()
                    .any(|f| !own.contains(f) && rest.contains(&format!(" {f} ")))
        })
    };
    out.retain(|d| exact.iter().any(|e| e.source == d.source) || named(d));
    out
}

/// The [`normalize`]d names of the folders `doc` lies in, by its OKG path and
/// its source path.
fn folders(doc: &Document) -> Vec<String> {
    [Path::new(&doc.rel), doc.source.as_path()]
        .into_iter()
        .filter_map(Path::parent)
        .flat_map(Path::components)
        .map(|part| normalize(&part.as_os_str().to_string_lossy()))
        .filter(|name| !name.is_empty())
        .collect()
}

/// #14319: what may stand before the verb that opens a request.
static LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^\s*(?:please,?\s+)?(?:(?:can|could|would|will)\s+you\s+(?:please\s+)?)?")
        .expect("static regex")
});

/// `question` from its first word after `please` and `can|could|would|will
/// you` on (#14319).
/// Test: `super::tests::writing_unit_tests::only_an_opening_verb_builds_a_title`.
pub fn request_of(question: &str) -> &str {
    &question[LEAD.find(question).map_or(0, |lead| lead.end())..]
}

/// #14319: the end of a sentence; the dot in `v1.2` or `a.md` is none.
static SENTENCE_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[.!?;](?:\s|$)|\n").expect("static regex"));

/// `text` up to the end of its first sentence (#14319).
///
/// What: a mark inside `title`, as in "Dr. Smith Notes", ends no sentence. The
/// title counts as written, in any case: "at noon. Lantern" is not the title
/// "Noon Lantern".
/// Test: `super::tests::writing_unit_tests::only_an_opening_verb_builds_a_title`,
/// `super::tests::writing_unit_tests::a_mark_in_a_title_ends_no_sentence`.
pub fn sentence_of<'a>(text: &'a str, title: &str) -> &'a str {
    let words: Vec<String> = title.split_whitespace().map(regex::escape).collect();
    let written = Regex::new(&format!("(?i){}", words.join(r"[^\S\n]+"))).ok();
    let in_title = |end: &Match<'_>| {
        written.iter().any(|title| {
            title
                .find_iter(text)
                .any(|t| t.start() <= end.start() && end.end() <= t.end())
        })
    };
    let end = SENTENCE_END.find_iter(text).find(|end| !in_title(end));
    &text[..end.map_or(text.len(), |end| end.start())]
}

/// #14319: a verb that asks to see a document, as the first word of
/// [`request_of`].
static OPENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:open|show|read|find|locate|display|(?:pull|bring|look)\s+up)\s")
        .expect("static regex")
});

/// #14319: the nouns [`TITLED`] takes for a document.
const NOUNS: &[&str] = &["draft", "document", "doc", "manuscript", "article", "file"];

/// Whether `question` asks to open the document titled `title`.
///
/// Why: #14319 — a title in another request ("Schedule a call about Weekly
/// Review") must not stop it, so only a phrasing that cannot mean anything
/// else counts.
/// What: an [`OPENS`] verb that opens the request, then, in its sentence,
/// only `me`, a determiner, [`OWN_SAVED`] words, [`NOUNS`] or
/// `titled|called|named`, then the title; and a noun stands before the title
/// or right after it, or nothing follows it.
/// Test: `super::tests::writing_unit_tests::only_a_plain_request_opens_a_title`.
pub fn opens_title(question: &str, title: &str) -> bool {
    let written = title;
    let title = normalize(title);
    let request = request_of(question);
    OPENS.find(request).is_some_and(|verb| {
        let rest = normalize(sentence_of(&request[verb.end()..], written));
        let mut rest = rest.as_str();
        let mut noun = false;
        loop {
            if let Some(after) = rest.strip_prefix(title.as_str())
                && (after.is_empty() || after.starts_with(' '))
            {
                let next = after.split_whitespace().next();
                return noun || next.is_none_or(|word| NOUNS.contains(&word));
            }
            let Some((word, tail)) = rest.split_once(' ') else {
                return false;
            };
            let filler = ["me", "the", "my", "our", "titled", "called", "named"];
            noun |= NOUNS.contains(&word);
            if !NOUNS.contains(&word) && !OWN_SAVED.contains(&word) && !filler.contains(&word) {
                return false;
            }
            rest = tail;
        }
    })
}

/// The editor link that opens `file`: [`EDITOR_ROUTE`] and the path,
/// percent-encoded except for letters, digits and `-._~/`.
/// Test: `super::tests::writing_unit_tests::the_editor_link_encodes_the_path`.
pub fn editor_link(file: &Path) -> String {
    let mut out = String::from(EDITOR_ROUTE);
    for byte in file.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
