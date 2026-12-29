//! Source labels: a document an answer names as its source must exist (#12860).
//!
//! Why: after a correction made only in chat, a model labelled the corrected
//! figure `Source: Juniper Orchard cost ledger addendum`, a document title
//! that is nowhere in the knowledge base, and did not say the figure came
//! from the user. No path was cited, so [`super::cited_sources`] (#12831)
//! does not see it. The engine checks the label itself, as #12831 does.
//! A rewrite that denies a real source is worse than a missed invented one,
//! so where the rule cannot tell, it leaves the answer alone.
//!
//! What, the whole rule:
//! - A source label is a line, outside fenced code, that starts (after
//!   spaces and an optional `-`, `*` or `+` list marker) with `Source:` or
//!   `Sources:`, any case, the word optionally in `*`/`_` emphasis. The
//!   label is the rest of that line. When that rest is empty, each list
//!   item (`-`, `*`, `+`, `1.` or `1)`) on the lines directly below, up to
//!   the first other line, is a label. Nothing else is a label: not `source`
//!   in prose, a table cell (`| Source |`), a quote (`> Source:`), a
//!   parenthesised `(source: …)`, or a heading.
//! - A label is kept byte for byte when it says the fact came from the
//!   conversation (a word `conversation`, `chat`, `correction`, `corrected`,
//!   `user` or `your`), or when ANY piece of it is a known source. Pieces are
//!   the whole label and its parts split at `,`, `;`, `|`, `(`, `)`, ` and `
//!   and ` & `. Words are lower-cased letters and digits; other characters
//!   are ignored. A piece is a known source when it holds `/`, `://`,
//!   `www.` or a markdown link (paths are #12831's), or when:
//!   - its words equal, or hold as a whole-word phrase, a known name: a
//!     title of an OKG document, the path, file name or stem of any file
//!     under the OKG, `knowledge base`, `knowledge graph` or `okg`;
//!   - a run of its words appears as a whole-word phrase in a successful
//!     tool result of this ask;
//!   - its words appear as whole words in the question, an earlier user turn
//!     of the replay window or a successful tool result;
//!   - it shares a word of three or more letters with the name or server of
//!     a successful tool call; or it names a live source (`calendar`,
//!     `gmail`, `mail`, `email`, `inbox`, `task`, `tasks`, `drive`, `slack`,
//!     `web`) when a tool other than `okg_search` succeeded in this ask.
//!
//!   A contained phrase counts only when it identifies a source: it has two
//!   or more words outside [`FILLER_WORDS`] (numbers and `v2`-style versions
//!   are filler too), or its one such word is the label's only one. So
//!   `ledger file` and `ledger.md:3` name the file `ledger.md`, while
//!   `Juniper Orchard cost ledger addendum` adds four words to `ledger` and
//!   is not kept by it.
//! - Any other label is replaced by [`conversation_note`]. When a figure of
//!   the answer is in a user turn but in no successful tool result and no
//!   OKG file, the note names those figures and credits them to the user's
//!   message (its correction, when that turn says `correct…`). Dates, times
//!   and years (`1900`–`2099`) are not figures.
//! - #13620: the OKG files and titles known are those a search of the
//!   assistant's own index returns for each label and for the answer's
//!   figures ([`OkgIndex`]); no folder is walked. A label is replaced only
//!   after a rank-free look: the index files that hold a label piece as a
//!   phrase, or that a `name.md` piece names, are added whatever their rank
//!   ([`OkgIndex::grep_files`]), so a real lower-ranked document keeps its
//!   label; a refused or over-long grep leaves the answer alone (H3). When a
//!   search is refused, or a hit markdown file could not be read for its
//!   title, the answer is returned byte for byte: a missed title proves no
//!   label false. When a hit
//!   file cannot be read whole (unreadable, or over [`FIGURE_SCAN_BYTES`]),
//!   no figure is credited to the user. Checking a checked answer again
//!   changes nothing.
//! - Cost: one search per label and one for the figures, only when the
//!   answer has a label, and, only when a label would be replaced, one grep
//!   for the phrases and one per file-name piece; [`checked`] does all its
//!   file reads in blocking tasks, off the async runtime: one head read per
//!   hit markdown file, and,
//!   only when a label is replaced and a figure is a candidate, each hit file
//!   at most once, at most [`FIGURE_SCAN_BYTES`] + 1 bytes each.
//!
//! What it cannot catch: a label that mixes a real source with an invented
//! one (`Source: Q3 Budget Memo and the Orchard addendum`); a label whose
//! words are a phrase the user typed, or a two-word phrase a tool result
//! holds; a label that names an existing document which does not hold the
//! figure; a title given in prose, a table or a quote rather than a
//! `Source:` line or a list item under one.
//!
//! Test: `super::tests::source_labels_tests` — the whole module.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

use super::attachments_input::ATTACHED_FILES;
use super::live_state::{ToolCallRecord, fenced};
use super::okg_docs::{self, normalize};
use super::okg_index::{self, OkgIndex};
use super::okg_search::OKG_SEARCH_TOOL_NAME;
use super::source_tools::reads_nothing;
use super::turn_log::TurnRecord;
use crate::assistants::AssistantHome;

/// Bytes of one OKG file read when looking for a figure.
const FIGURE_SCAN_BYTES: u64 = 256 * 1024;

/// Longest run of label words matched against a tool result.
const MAX_PHRASE_WORDS: usize = 8;

/// Label words that say the fact came from the conversation.
const CONVERSATION_WORDS: &[&str] = &[
    "conversation",
    "chat",
    "correction",
    "corrected",
    "user",
    "your",
];

/// Labels that name the knowledge base itself.
const STORE_NAMES: &[&str] = &["knowledge base", "knowledge graph", "okg"];

/// Words that name a live source a non-OKG tool reads.
const LIVE_WORDS: &[&str] = &[
    "calendar", "gmail", "mail", "email", "inbox", "task", "tasks", "drive", "slack", "web",
];

/// The [`LIVE_WORDS`] sources `text` names, one plural `s` allowed (#14330).
pub(super) fn live_sources(text: &str) -> Vec<&'static str> {
    let words = normalize(text);
    let names = |w: &str, live: &str| w == live || w.strip_suffix('s') == Some(live);
    LIVE_WORDS
        .iter()
        .copied()
        .filter(|live| words.split(' ').any(|w| names(w, live)))
        .collect()
}

/// Whether `text` names a [`LIVE_WORDS`] source (#14330).
pub(super) fn names_live_source(text: &str) -> bool {
    !live_sources(text).is_empty()
}

/// Words that do not identify a source: articles, file kinds, places in a file.
// #12860: a real name plus these words is still that name (`ledger file`).
const FILLER_WORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "of",
    "in",
    "from",
    "see",
    "per",
    "at",
    "file",
    "files",
    "document",
    "doc",
    "docs",
    "page",
    "pages",
    "p",
    "line",
    "lines",
    "section",
    "sheet",
    "spreadsheet",
    "note",
    "notes",
    "md",
    "markdown",
    "txt",
    "pdf",
    "csv",
    "version",
    "draft",
    "copy",
    "source",
    "sources",
];

/// What the OKG holds: the normalised names of its files and documents.
#[derive(Debug, Default)]
pub struct Knowledge {
    /// Normalised titles, paths, file names and stems.
    names: HashSet<String>,
    /// Every file under the OKG, for the figure scan.
    files: Vec<PathBuf>,
}

impl Knowledge {
    /// What the OKG files `files` (search hits, absolute paths under `okg`)
    /// name: their paths, file names, stems and document titles; `None` when
    /// a markdown file's title could not be read, so a missed title never
    /// makes a real label look false. The search already dropped hits whose
    /// file is gone.
    ///
    /// Why: #13620 — a walk over the whole OKG cost tens of seconds per ask.
    /// What: one head read per markdown file ([`okg_docs::documents_of`]),
    /// no walk and no stat.
    /// Test: `super::tests::source_labels_tests::each_label_form_is_kept_or_replaced_by_the_rule`,
    /// `super::tests::source_labels_tests::an_unreadable_markdown_file_leaves_the_answer_alone`.
    pub fn of_files(okg: &Path, files: &[PathBuf]) -> Option<Self> {
        let mut kb = Self::default();
        // #12860: an unreadable markdown file may hold a title, so no label is proved false.
        let (docs, skipped) = okg_docs::documents_of(okg, files);
        if skipped > 0 {
            return None;
        }
        for path in files {
            let rel = okg_docs::rel_path(okg, path);
            kb.names.insert(normalize(&rel));
            for part in [path.file_name(), path.file_stem()].into_iter().flatten() {
                kb.names.insert(normalize(&part.to_string_lossy()));
            }
            kb.files.push(path.clone());
        }
        kb.names.extend(
            docs.iter()
                .flat_map(|d| d.titles.iter())
                .map(|t| normalize(t)),
        );
        kb.names.remove("");
        Some(kb)
    }

    /// Which of `wanted` some OKG file holds, reading each file at most once;
    /// `None` when a file cannot be read whole, since it may hold any of them.
    // #12860: one pass for every figure, instead of one full pass per figure.
    fn held_figures(&self, wanted: &BTreeSet<String>) -> Option<BTreeSet<String>> {
        use std::io::Read;
        let mut held = BTreeSet::new();
        for f in &self.files {
            if held.len() == wanted.len() {
                break;
            }
            let mut bytes = Vec::new();
            let file = std::fs::File::open(f).ok()?;
            file.take(FIGURE_SCAN_BYTES + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            if bytes.len() as u64 > FIGURE_SCAN_BYTES {
                return None;
            }
            let found = figures(&String::from_utf8_lossy(&bytes));
            held.extend(wanted.intersection(&found).cloned());
        }
        Some(held)
    }
}

/// `answer` with every source label that names no known source replaced.
///
/// Why: the one call site, in the ask engine after [`super::cited_sources`],
/// so a plain ask and a thread ask both get it before any log write.
/// What: returns `answer` unchanged, without touching the disk, when it has
/// no label; else searches the bound index ([`searched_files`], #13620),
/// builds [`Knowledge::of_files`] and applies [`check`] with the question and
/// the window's user turns, both in one blocking task off the async runtime.
/// Test: `super::tests::source_labels_tests::an_invented_title_after_a_chat_correction_is_credited_to_the_user`,
/// `super::tests::source_labels_tests::a_thread_ask_gets_the_same_check`,
/// `super::tests::source_labels_tests::a_refused_search_leaves_the_answer_alone`.
pub async fn checked(
    answer: &str,
    home: &AssistantHome,
    question: &str,
    window: &[TurnRecord],
    calls: &[ToolCallRecord],
) -> String {
    if labels(answer).is_empty() {
        return answer.to_string();
    }
    // #13620: the files to judge labels against come from the bound index.
    let Some(mut files) = searched_files(home, answer).await else {
        return answer.to_string();
    };
    let mut user: Vec<String> = window.iter().map(|t| t.question.clone()).collect();
    user.push(question.to_string());
    let mut verdict = judged(home, &files, &user, answer, calls).await;
    // #13620 H3: a label is replaced only after a rank-free look for the
    // documents it names; the top hits alone are not the whole index.
    if matches!(verdict, Some(Some(_))) {
        let Some(named) = named_files(home, answer).await else {
            return answer.to_string();
        };
        let before = files.len();
        files.extend(named);
        if files.len() > before {
            verdict = judged(home, &files, &user, answer, calls).await;
        }
    }
    match verdict {
        Some(Some(out)) => {
            tracing::warn!(instance = %home.id(), "ask: source labels naming no document were replaced");
            out
        }
        Some(None) => answer.to_string(),
        None => {
            tracing::debug!(instance = %home.id(), "ask: OKG not fully scanned; source labels left alone");
            answer.to_string()
        }
    }
}

/// [`check`] of `answer` against [`Knowledge::of_files`] over `files`, in
/// one blocking task: `Some(Some(out))` when a label is replaced,
/// `Some(None)` when none is, `None` when the files could not be read.
async fn judged(
    home: &AssistantHome,
    files: &BTreeSet<PathBuf>,
    user: &[String],
    answer: &str,
    calls: &[ToolCallRecord],
) -> Option<Option<String>> {
    let okg = home.okg_dir();
    let files: Vec<PathBuf> = files.iter().cloned().collect();
    let (user, text, calls) = (user.to_vec(), answer.to_string(), calls.to_vec());
    // #12860: the figure reads in `check` run here too, never on the runtime.
    let task = tokio::task::spawn_blocking(move || {
        let kb = Knowledge::of_files(&okg, &files)?;
        let user: Vec<&str> = user.iter().map(String::as_str).collect();
        match check(&text, &kb, &user, &calls) {
            Cow::Borrowed(_) => Some(None),
            Cow::Owned(out) => Some(Some(out)),
        }
    });
    task.await.ok().flatten()
}

/// Every index file that holds a label piece of `answer` as a phrase, or is
/// named by a piece that is a file name, whatever its search rank; `None`
/// when a grep is refused or lists too many files (#13620 H3).
///
/// What: a piece's words, less [`FILLER_WORDS`] at either end, match as a
/// whole-word phrase across any non-word characters; one grep holds every
/// phrase. A piece shaped `name.md` (`.markdown`, `.txt`), with an optional
/// `:line`, is one grep of that basename.
/// Test: `super::tests::source_labels_tests::a_label_naming_a_lower_ranked_document_is_kept`.
async fn named_files(home: &AssistantHome, answer: &str) -> Option<BTreeSet<PathBuf>> {
    // #13620: `\p{N}`, not `\p{Numeric}` (no such class: the grep never
    // compiled, so every label was left alone); with `\p{Alphabetic}` it is
    // `char::is_alphanumeric`, the word test of `normalize`.
    const SEP: &str = r"[^\p{Alphabetic}\p{N}]";
    let (mut phrases, mut names) = (BTreeSet::new(), BTreeSet::new());
    for range in labels(answer) {
        for piece in pieces(&answer[range]) {
            let words = normalize(piece);
            let mut words: Vec<&str> = words.split(' ').filter(|w| !w.is_empty()).collect();
            while words.first().is_some_and(|w| FILLER_WORDS.contains(w)) {
                words.remove(0);
            }
            while words.last().is_some_and(|w| FILLER_WORDS.contains(w)) {
                words.pop();
            }
            if !words.is_empty() {
                let escaped: Vec<String> = words.iter().map(|w| regex::escape(w)).collect();
                phrases.insert(escaped.join(&format!("{SEP}+")));
            }
            if let Some(name) = file_name_pattern().captures(piece.trim()) {
                names.insert(name[1].to_string());
            }
        }
    }
    let index = OkgIndex::for_home(home);
    let mut files = BTreeSet::new();
    let mut greps: Vec<(String, Option<String>)> =
        names.into_iter().map(|n| (".".into(), Some(n))).collect();
    if !phrases.is_empty() {
        let all = phrases.into_iter().collect::<Vec<_>>().join("|");
        greps.push((format!("(?:^|{SEP})(?:{all})(?:{SEP}|$)"), None));
    }
    for (pattern, glob) in greps {
        match index.grep_files(&pattern, glob.as_deref()).await {
            Ok(found) => files.extend(found),
            Err(e) => {
                tracing::debug!(instance = %home.id(), error = %e, "ask: source labels left alone");
                return None;
            }
        }
    }
    Some(files)
}

/// The hit files of one search per label of `answer` and one for its
/// figures; `None` when any search is refused (#13620).
/// Test: `super::tests::source_labels_tests::a_refused_search_leaves_the_answer_alone`.
async fn searched_files(home: &AssistantHome, answer: &str) -> Option<BTreeSet<PathBuf>> {
    let index = OkgIndex::for_home(home);
    let mut queries: Vec<String> = labels(answer)
        .into_iter()
        .map(|r| answer[r].to_string())
        .collect();
    let figures = figures(answer);
    if !figures.is_empty() {
        queries.push(figures.into_iter().collect::<Vec<_>>().join(" "));
    }
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    for query in queries {
        match index.search(&query, okg_index::TOP_K).await {
            Ok(hits) => files.extend(hits.into_iter().map(|h| h.path)),
            Err(e) => {
                tracing::debug!(instance = %home.id(), error = %e, "ask: source labels left alone");
                return None;
            }
        }
    }
    Some(files)
}

/// `answer` with each label that names no known source, against `kb`, the
/// `user` turns and `calls`, replaced by [`conversation_note`]; borrowed when
/// none is. It may read OKG files, so an async caller runs it off the runtime.
/// Test: `super::tests::source_labels_tests::each_label_form_is_kept_or_replaced_by_the_rule`,
/// `super::tests::source_labels_tests::a_label_holding_a_known_name_is_kept`,
/// `super::tests::source_labels_tests::a_checked_answer_is_unchanged_by_a_second_check`,
/// `super::tests::attachments_guard_tests::an_attached_file_is_no_live_source`.
pub fn check<'a>(
    answer: &'a str,
    kb: &Knowledge,
    user: &[&str],
    calls: &[ToolCallRecord],
) -> Cow<'a, str> {
    // #13773: a call that reads nothing is no source.
    let ok: Vec<&ToolCallRecord> = calls
        .iter()
        .filter(|c| c.ok && !reads_nothing(&c.name))
        .collect();
    // #14330: an attached file is no tool: it backs a label naming the file or
    // its content. One naming a live source is the file's only as a file name.
    let (files, ok_calls): (Vec<&ToolCallRecord>, Vec<&ToolCallRecord>) =
        ok.iter().copied().partition(|c| c.name == ATTACHED_FILES);
    let files: Vec<String> = files.iter().map(|c| padded(&c.text)).collect();
    let results: Vec<String> = ok_calls.iter().map(|c| padded(&c.text)).collect();
    let mut read: Vec<String> = user.iter().map(|u| padded(u)).collect();
    read.extend(results.iter().cloned());
    let tool_words: HashSet<String> = ok_calls
        .iter()
        .flat_map(|c| [c.name.as_str(), c.server.as_str()])
        .flat_map(|s| {
            normalize(s)
                .split(' ')
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|w| w.len() >= 3 && w != "mcp")
        .collect();
    let live = ok_calls.iter().any(|c| c.name != OKG_SEARCH_TOOL_NAME);
    let of_file = |piece: &str, words: &str| {
        (piece.contains('.') || !names_live_source(piece))
            && (holds_name(words, kb, &files)
                || files.iter().any(|f| f.contains(&format!(" {words} "))))
    };
    let known = |piece: &str| {
        let words = normalize(piece);
        let raw = piece.contains('/') || piece.contains("www.") || piece.contains("](");
        raw || (!words.is_empty()
            && (kb.names.contains(&words)
                || STORE_NAMES.contains(&words.as_str())
                || holds_name(&words, kb, &results)
                || of_file(piece, &words)
                || read.iter().any(|r| r.contains(&format!(" {words} ")))
                || words.split(' ').any(|w| tool_words.contains(w))
                || (live && words.split(' ').any(|w| LIVE_WORDS.contains(&w)))))
    };
    let false_labels: Vec<_> = labels(answer)
        .into_iter()
        .filter(|l| !credits_conversation(&answer[l.clone()]))
        .filter(|l| !pieces(&answer[l.clone()]).any(&known))
        .collect();
    if false_labels.is_empty() {
        return Cow::Borrowed(answer);
    }
    let credit = user_figures(answer, user, &ok, kb);
    let mut out = String::with_capacity(answer.len() + 128);
    let mut at = 0;
    for label in false_labels {
        out.push_str(&answer[at..label.start]);
        out.push_str(&conversation_note(&answer[label.clone()], credit.as_ref()));
        at = label.end;
    }
    out.push_str(&answer[at..]);
    Cow::Owned(out)
}

/// Whether the normalised `words` of a piece hold a known name, or a run of
/// them is in a successful tool result, as a phrase that identifies a source.
// #12860: a real title with extra words (`the Q3 Budget Memo v2`) is that title.
fn holds_name(words: &str, kb: &Knowledge, results: &[String]) -> bool {
    let padded_words = format!(" {words} ");
    let all: Vec<&str> = words.split(' ').collect();
    let core = core_words(&all);
    let named = kb
        .names
        .iter()
        .map(String::as_str)
        .chain(STORE_NAMES.iter().copied())
        .any(|n| identifies(n, &core) && padded_words.contains(&format!(" {n} ")));
    named
        || (0..all.len()).any(|i| {
            (i + 1..=all.len().min(i + MAX_PHRASE_WORDS)).any(|j| {
                let run = all[i..j].join(" ");
                identifies(&run, &core) && results.iter().any(|r| r.contains(&format!(" {run} ")))
            })
        })
}

/// Whether the phrase `name` identifies a source inside a label whose
/// non-filler words are `label_core`: two or more of its own, or the one.
fn identifies(name: &str, label_core: &[&str]) -> bool {
    let all: Vec<&str> = name.split(' ').collect();
    let core = core_words(&all);
    core.len() >= 2 || (core.len() == 1 && core == label_core)
}

/// The words of `words` that are not filler, numbers or `v2`-style versions.
fn core_words<'a>(words: &[&'a str]) -> Vec<&'a str> {
    words
        .iter()
        .copied()
        .filter(|w| {
            let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
            !(FILLER_WORDS.contains(w)
                || digits(w)
                || w.strip_prefix('v').is_some_and(digits)
                || w.strip_prefix('p').is_some_and(digits))
        })
        .collect()
}

/// Figures credited to the user, and whether a turn holding them corrects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserFigures {
    /// The figures, sorted as text.
    pub figures: Vec<String>,
    /// Whether a user turn holding one says `correct…`.
    pub correction: bool,
}

/// The text that replaces a `label` naming no known source, crediting
/// `credit`'s figures to the user when given.
/// Test: `super::tests::source_labels_tests::an_invented_title_after_a_chat_correction_is_credited_to_the_user`.
pub fn conversation_note(label: &str, credit: Option<&UserFigures>) -> String {
    let title = label.replace(['`', '*'], "");
    let title = title.trim().trim_end_matches(['.', ',', ';', ':']).trim();
    let missing = format!("no document named `{title}` is in this assistant's knowledge base");
    match credit {
        None => format!("this conversation ({missing})"),
        Some(c) => format!(
            "the user's {} in this conversation, not a document, for {} ({missing})",
            if c.correction {
                "correction"
            } else {
                "message"
            },
            c.figures.join(", "),
        ),
    }
}

/// The byte range of each label's text (after `Source:`, or each list item
/// under an empty `Sources:`), outside fences, in order.
/// Test: `super::tests::source_labels_tests::list_items_under_a_sources_header_are_labels`.
fn labels(answer: &str) -> Vec<Range<usize>> {
    let fences = fenced(answer);
    let mut out = Vec::new();
    for c in label_pattern().captures_iter(answer) {
        let (Some(whole), Some(label)) = (c.get(0), c.get(1)) else {
            continue;
        };
        if !label.is_empty() {
            out.push(label.range());
            continue;
        }
        // #12860: a bare `Sources:` header; the list items below it are the labels.
        let mut at = whole.end() + 1;
        while let Some(line) = answer.get(at..).filter(|s| !s.is_empty()) {
            let end = line.find('\n').map_or(answer.len(), |n| at + n);
            let line = &answer[at..end];
            let item = item_pattern().captures(line).and_then(|i| i.get(1));
            match item {
                Some(i) if !label_pattern().is_match(line) && !i.is_empty() => {
                    out.push(at + i.start()..at + i.end());
                }
                _ => break,
            }
            at = end + 1;
        }
    }
    out.retain(|r| !r.is_empty() && !fences.iter().any(|f| f.start < r.end && r.start < f.end));
    out.sort_by_key(|r| r.start);
    out.dedup();
    out
}

/// Whether `label` says the fact came from the conversation.
fn credits_conversation(label: &str) -> bool {
    normalize(label)
        .split(' ')
        .any(|w| CONVERSATION_WORDS.contains(&w))
}

/// The whole label, then its parts split at the separators in the module doc.
fn pieces(label: &str) -> impl Iterator<Item = &str> {
    std::iter::once(label).chain(
        separator_pattern()
            .split(label)
            .map(str::trim)
            .filter(|p| !p.is_empty()),
    )
}

/// The answer's figures that a user turn holds and no successful tool result
/// or OKG file does; `None` when there are none, or when an OKG file that
/// may hold one cannot be read whole.
fn user_figures(
    answer: &str,
    user: &[&str],
    ok: &[&ToolCallRecord],
    kb: &Knowledge,
) -> Option<UserFigures> {
    let read: BTreeSet<String> = ok.iter().flat_map(|c| figures(&c.text)).collect();
    let candidates: BTreeSet<String> = figures(answer)
        .into_iter()
        .filter(|f| user.iter().any(|u| figures(u).contains(f)))
        .filter(|f| !read.contains(f))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    // #12860: an unreadable file may hold the figure, so nothing is credited.
    let held = kb.held_figures(&candidates)?;
    let from_user: Vec<String> = candidates.difference(&held).cloned().collect();
    if from_user.is_empty() {
        return None;
    }
    let correction = user.iter().any(|u| {
        normalize(u).split(' ').any(|w| w.starts_with("correct"))
            && from_user.iter().any(|f| figures(u).contains(f))
    });
    Some(UserFigures {
        figures: from_user,
        correction,
    })
}

/// The numbers of two or more digits in `text`, separators removed; dates,
/// times and years are not figures.
/// Test: `super::tests::source_labels_tests::a_date_in_a_correction_is_not_a_figure`.
fn figures(text: &str) -> BTreeSet<String> {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        // #12860: dates and times match first, as one token, so they are skipped whole.
        Regex::new(
            r"\d{4}-\d{1,2}-\d{1,2}|\d{1,2}[/.]\d{1,2}[/.]\d{2,4}|\d{1,2}:\d{2}|\d[\d,]*(?:\.\d+)?",
        )
        .expect("figure pattern is a valid static regex")
    });
    pattern
        .find_iter(text)
        .map(|m| m.as_str())
        .filter(|s| !s.contains(['-', '/', ':']) && !is_date_like(s))
        .map(|s| s.trim_end_matches(',').replace(',', ""))
        .filter(|f| f.chars().filter(char::is_ascii_digit).count() >= 2)
        .filter(|f| !is_year(f))
        .collect()
}

/// Whether a dotted token is a `d.m.yyyy` date rather than a decimal.
fn is_date_like(s: &str) -> bool {
    s.matches('.').count() == 2
}

/// Whether `f` is a year, 1900 to 2099.
fn is_year(f: &str) -> bool {
    f.len() == 4 && (f.starts_with("19") || f.starts_with("20")) && !f.contains('.')
}

/// `text` normalised, with a space at each end for whole-word containment.
fn padded(text: &str) -> String {
    format!(" {} ", normalize(text))
}

/// A `Source:` line; group 1 is the label text.
fn label_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?im)^[ \t]*(?:[-*+][ \t]+)?(?:\*\*|__|\*|_)?sources?(?:\*\*|__|\*|_)?[ \t]*:(?:\*\*|__|\*|_)?[ \t]*([^\n]*?)[ \t]*$")
            .expect("label pattern is a valid static regex")
    })
}

/// A list item line; group 1 is its text.
fn item_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"^[ \t]*(?:[-*+]|\d+[.)])[ \t]+([^\n]*?)[ \t]*$")
            .expect("item pattern is a valid static regex")
    })
}

/// A label piece that is a file name, with an optional `:line` suffix.
fn file_name_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)^`?([\w.-]+\.(?:md|markdown|txt))`?(?::\d+)?$")
            .expect("file name pattern is a valid static regex")
    })
}

/// The separators between a label's parts.
fn separator_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)[,;|()]| and | & ").expect("separator pattern is a valid static regex")
    })
}
