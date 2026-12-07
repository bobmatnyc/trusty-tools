//! Source labels: a document an answer names as its source must exist (#12860).
//!
//! Why: after a correction made only in chat, a model labelled the corrected
//! figure `Source: Juniper Orchard cost ledger addendum`, a document title
//! that is nowhere in the knowledge base, and did not say the figure came
//! from the user. No path was cited, so [`super::cited_sources`] (#12831)
//! does not see it. The engine checks the label itself, as #12831 does.
//!
//! What, the whole rule:
//! - A source label is a line, outside fenced code, that starts (after
//!   spaces and an optional `-`, `*` or `+` list marker) with `Source:` or
//!   `Sources:`, any case, the word optionally in `*`/`_` emphasis. The
//!   label is the rest of that line. Nothing else is a label: not `source`
//!   in prose, a table cell (`| Source |`), a quote (`> Source:`), a
//!   parenthesised `(source: …)`, or a heading.
//! - A label is kept byte for byte when it says the fact came from the
//!   conversation (a word `conversation`, `chat`, `correction`, `corrected`,
//!   `user` or `your`), or when ANY piece of it is a known source. Pieces are
//!   the whole label and its parts split at `,`, `;`, `|`, `(`, `)`, ` and `
//!   and ` & `. A piece is a known source when it holds `/`, `://`,
//!   `www.` or a markdown link (paths are #12831's), or when its words
//!   (lower-cased letters and digits; other characters ignored) equal: a
//!   title of an OKG document, the path, file name or stem of any file under
//!   the OKG, `knowledge base`, `knowledge graph` or `okg`; or appear as whole
//!   words in the question, an earlier user turn of the replay window or a
//!   successful tool result of this ask; or share a word of three or more
//!   letters with the name or server of a successful tool call; or name a
//!   live source (`calendar`, `gmail`, `mail`, `email`, `inbox`, `task`,
//!   `tasks`, `drive`, `slack`, `web`) when a tool other than `okg_search`
//!   succeeded in this ask. Matching is word-exact, never fuzzy: a near miss
//!   in case or punctuation is the same words, so it is kept.
//! - Any other label is replaced by [`conversation_note`]. When a figure of
//!   the answer is in a user turn but in no successful tool result and no
//!   OKG file, the note names those figures and credits them to the user's
//!   message (its correction, when that turn says `correct…`).
//! - When the OKG holds more than [`MAX_FILES_SCANNED`] files, or cannot be
//!   walked, the answer is returned byte for byte: a scan that stopped early
//!   proves no label false. Checking a checked answer again changes nothing.
//!
//! What it cannot catch: a label that also names one real source
//! (`Source: ledger and the Orchard addendum`); a label that names an
//! existing document which does not hold the figure; a title given in prose
//! or a table rather than a `Source:` line.
//!
//! Test: `super::tests::source_labels_tests` — the whole module.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

use super::live_state::{ToolCallRecord, fenced};
use super::okg_docs::{self, normalize};
use super::okg_search::{MAX_FILES_SCANNED, OKG_SEARCH_TOOL_NAME};
use super::turn_log::TurnRecord;
use crate::assistants::AssistantHome;

/// Bytes of one OKG file read when looking for a figure.
const FIGURE_SCAN_BYTES: u64 = 256 * 1024;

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

/// What the OKG holds: the normalised names of its files and documents.
#[derive(Debug, Default)]
pub struct Knowledge {
    /// Normalised titles, paths, file names and stems.
    names: HashSet<String>,
    /// Every file under the OKG, for the figure scan.
    files: Vec<PathBuf>,
}

impl Knowledge {
    /// The OKG under `okg`; `None` when it holds more than `budget` files,
    /// so a truncated scan never makes a real label look false.
    /// Test: `super::tests::source_labels_tests::a_scan_over_the_cap_leaves_the_answer_alone`.
    pub fn scan(okg: &Path, budget: usize) -> Option<Self> {
        let mut kb = Self::default();
        if !okg.exists() {
            // No OKG: no document exists, so the scan is complete and empty.
            return Some(kb);
        }
        for entry in walkdir::WalkDir::new(okg).follow_links(false) {
            let entry = entry.ok()?;
            if !entry.file_type().is_file() {
                continue;
            }
            if kb.files.len() == budget {
                return None;
            }
            let path = entry.path();
            let rel = okg_docs::rel_path(okg, path);
            kb.names.insert(normalize(&rel));
            for part in [path.file_name(), path.file_stem()].into_iter().flatten() {
                kb.names.insert(normalize(&part.to_string_lossy()));
            }
            kb.files.push(path.to_path_buf());
        }
        let docs = okg_docs::documents(okg, budget);
        kb.names.extend(
            docs.iter()
                .flat_map(|d| d.titles.iter())
                .map(|t| normalize(t)),
        );
        kb.names.remove("");
        Some(kb)
    }

    /// Whether some OKG file holds `figure` as a whole number.
    fn holds_figure(&self, figure: &str) -> bool {
        use std::io::Read;
        self.files.iter().any(|f| {
            let mut bytes = Vec::new();
            let read = std::fs::File::open(f)
                .and_then(|file| file.take(FIGURE_SCAN_BYTES).read_to_end(&mut bytes));
            read.is_ok() && figures(&String::from_utf8_lossy(&bytes)).contains(figure)
        })
    }
}

/// `answer` with every source label that names no known source replaced.
///
/// Why: the one call site, in the ask engine after [`super::cited_sources`],
/// so a plain ask and a thread ask both get it before any log write.
/// What: returns `answer` unchanged, without touching the disk, when it has
/// no label; else scans the OKG off the async runtime and applies [`check`]
/// with the question and the window's user turns.
/// Test: `super::tests::source_labels_tests::an_invented_title_after_a_chat_correction_is_credited_to_the_user`,
/// `super::tests::source_labels_tests::a_thread_ask_gets_the_same_check`.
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
    let okg = home.okg_dir();
    let scanned = tokio::task::spawn_blocking(move || Knowledge::scan(&okg, MAX_FILES_SCANNED));
    let Ok(Some(kb)) = scanned.await else {
        tracing::debug!(instance = %home.id(), "ask: OKG not fully scanned; source labels left alone");
        return answer.to_string();
    };
    let mut user: Vec<&str> = window.iter().map(|t| t.question.as_str()).collect();
    user.push(question);
    let out = check(answer, &kb, &user, calls);
    if let Cow::Owned(_) = out {
        tracing::warn!(instance = %home.id(), "ask: source labels naming no document were replaced");
    }
    out.into_owned()
}

/// `answer` with each label that names no known source, against `kb`, the
/// `user` turns and `calls`, replaced by [`conversation_note`]; borrowed when
/// none is.
/// Test: `super::tests::source_labels_tests::each_label_form_is_kept_or_replaced_by_the_rule`,
/// `super::tests::source_labels_tests::a_checked_answer_is_unchanged_by_a_second_check`.
pub fn check<'a>(
    answer: &'a str,
    kb: &Knowledge,
    user: &[&str],
    calls: &[ToolCallRecord],
) -> Cow<'a, str> {
    let ok: Vec<&ToolCallRecord> = calls.iter().filter(|c| c.ok).collect();
    let mut read: Vec<String> = user.iter().map(|u| padded(u)).collect();
    read.extend(ok.iter().map(|c| padded(&c.text)));
    let tool_words: HashSet<String> = ok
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
    let live = ok.iter().any(|c| c.name != OKG_SEARCH_TOOL_NAME);
    let known = |piece: &str| {
        let words = normalize(piece);
        let raw = piece.contains('/') || piece.contains("www.") || piece.contains("](");
        raw || (!words.is_empty()
            && (kb.names.contains(&words)
                || STORE_NAMES.contains(&words.as_str())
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

/// The byte range of each label's text (after `Source:`), outside fences.
fn labels(answer: &str) -> Vec<std::ops::Range<usize>> {
    let fences = fenced(answer);
    label_pattern()
        .captures_iter(answer)
        .filter_map(|c| c.get(1))
        .map(|m| m.range())
        .filter(|r| !r.is_empty() && !fences.iter().any(|f| f.start < r.end && r.start < f.end))
        .collect()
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
/// or OKG file does; `None` when there are none.
fn user_figures(
    answer: &str,
    user: &[&str],
    ok: &[&ToolCallRecord],
    kb: &Knowledge,
) -> Option<UserFigures> {
    let read: BTreeSet<String> = ok.iter().flat_map(|c| figures(&c.text)).collect();
    let from_user: Vec<String> = figures(answer)
        .into_iter()
        .filter(|f| user.iter().any(|u| figures(u).contains(f)))
        .filter(|f| !read.contains(f) && !kb.holds_figure(f))
        .collect();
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

/// The numbers of two or more digits in `text`, separators removed.
fn figures(text: &str) -> BTreeSet<String> {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        Regex::new(r"\d[\d,]*(?:\.\d+)?").expect("figure pattern is a valid static regex")
    });
    pattern
        .find_iter(text)
        .map(|m| m.as_str().trim_end_matches(',').replace(',', ""))
        .filter(|f| f.chars().filter(char::is_ascii_digit).count() >= 2)
        .collect()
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

/// The separators between a label's parts.
fn separator_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?i)[,;|()]| and | & ").expect("separator pattern is a valid static regex")
    })
}
