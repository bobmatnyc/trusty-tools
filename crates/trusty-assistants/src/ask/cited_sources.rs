//! Cited sources: a file an answer cites must be one this ask could read (#12831).
//!
//! Why: after a correction made only in chat, a local model cited
//! `sources/ledger-addendum.md`, a file that never existed; the OKG held only
//! `sources/ledger.md`. Prompt wording does not bind a model, so the engine
//! checks every cited path itself before the answer is returned or logged.
//!
//! What, the whole rule:
//! - A cited path is the target of a markdown link `[label](target)`, or a
//!   whitespace-delimited token outside any link that contains `/`; either
//!   way its extension is one `okg_search` reads (`md`, `markdown`, `txt`)
//!   and it carries no URL scheme other than `okg://`. A trailing `:line`,
//!   `:line-line` or `#anchor` is not part of the path. A bare file name with
//!   no `/` is not a cited path. Fenced code blocks and an earlier
//!   [`conversation_note`] are not read for cited paths.
//! - A cited path resolves when it is a whole path token of the question or
//!   of a successful tool result of this ask (the same token rule), or when
//!   it names an entry under the instance's OKG directory: as a relative
//!   path, an absolute path inside that directory, an OKG-rooted `/…` path,
//!   or `okg://<this instance>/…`. A path with a `..` component never
//!   resolves through the OKG. A file `save_markdown` saved this turn also
//!   resolves by its project-relative `media/<kind>/<file>` path (#12795),
//!   and so does the path a `save_markdown` refusal names as already saved
//!   with this exact text, since that refusal found the file on disk. A
//!   `media/<kind>/<doc-id>.md` path resolves whenever that regular file is
//!   under the project root, whichever turn saved it (#12795).
//! - An answer whose cited paths all resolve is returned byte for byte.
//!   Each unresolved one — the whole link, or the token with any enclosing
//!   backticks — is replaced by [`conversation_note`], which says the fact
//!   came from this conversation and that no such file exists. Checking a
//!   checked answer again changes nothing.
//!
//! Test: `super::tests::cited_sources_tests` — the whole module.

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Component, Path};
use std::sync::OnceLock;

use regex::Regex;

use super::live_state::{ToolCallRecord, fenced};
use super::save_markdown::category::{MEDIA_DIR, project_root};
use super::save_markdown::gated::already_saved;
use super::save_markdown::media_read;
use super::save_markdown::{SAVE_MARKDOWN_TOOL_NAME, saved_files};
use crate::assistants::AssistantHome;

/// File extensions a cited path must carry: the ones `okg_search` reads.
const EXTENSIONS: &[&str] = &["md", "markdown", "txt"];

/// The scheme of an instance's own OKG address, `okg://<id>/…`.
const OKG_SCHEME: &str = "okg://";

/// [`conversation_note`] before and after the path.
const NOTE_HEAD: &str = "this conversation (no file `";
const NOTE_TAIL: &str = "` exists in this assistant's knowledge base)";

/// `answer` with every cited path that does not resolve replaced.
///
/// Why: the one call site in the ask engine, after the turn has run.
/// What: the evidence is `question` and the text of every call in `calls`
/// that succeeded; a failed call's text (which can echo a path it never
/// read) is not evidence. A project file this turn saved adds its
/// [`media_relative`] path, and a refused duplicate save the path it names
/// ([`already_saved`]). Then applies [`check`].
/// Test: `super::tests::cited_sources_tests::a_chat_only_correction_never_cites_a_missing_file`,
/// `super::tests::cited_sources_tests::an_already_saved_refusal_is_evidence_only_for_the_path_it_names`,
/// `super::tests::cited_sources_tests::a_compliant_answer_is_returned_byte_for_byte`,
/// `super::tests::cited_sources_tests::a_path_the_user_typed_is_not_rewritten`,
/// `super::tests::cited_sources_tests::a_tool_error_that_echoes_the_path_does_not_make_it_real`.
pub fn checked<'a>(
    answer: &'a str,
    home: &AssistantHome,
    question: &str,
    calls: &[ToolCallRecord],
) -> Cow<'a, str> {
    let mut read = vec![question.to_string()];
    read.extend(calls.iter().filter(|c| c.ok).map(|c| c.text.clone()));
    // #12795: a project file saved this turn is real; the model cites it relative.
    read.extend(
        saved_files(calls)
            .iter()
            .filter_map(|(_, p)| media_relative(p)),
    );
    // #12831: a refused duplicate save names a file that is on disk.
    read.extend(
        calls
            .iter()
            .filter(|c| c.name == SAVE_MARKDOWN_TOOL_NAME)
            .filter_map(|c| already_saved(&c.text))
            .map(str::to_string),
    );
    check(answer, home, &read)
}

/// `media/<kind>/<file>`, the project-relative form of a saved `path`, when
/// its last three components have that shape; `None` otherwise.
/// Test: `super::tests::cited_sources_tests::a_project_file_saved_this_turn_is_cited_without_a_note`,
/// `super::tests::cited_sources_tests::a_media_path_not_saved_this_turn_still_gets_the_note`.
fn media_relative(path: &str) -> Option<String> {
    let mut tail = Path::new(path).components().rev().map(|c| c.as_os_str());
    let file = tail.next()?.to_str()?;
    let kind = tail.next()?.to_str()?;
    (tail.next()? == MEDIA_DIR).then(|| format!("{MEDIA_DIR}/{kind}/{file}"))
}

/// `answer` with every cited path that resolves neither as a whole path token
/// of `read` nor under `home`'s OKG replaced by [`conversation_note`];
/// borrowed when none is.
///
/// Why: the rule in the module doc, apart from the engine, so a test can
/// state each case directly.
/// What: copies fenced code and earlier notes unchanged; in the text between
/// them, checks each link target and the tokens between links. Logs the
/// number of replaced citations, never the answer.
/// Test: `super::tests::cited_sources_tests::each_citation_form_resolves_by_the_rule`,
/// `super::tests::cited_sources_tests::a_checked_answer_is_unchanged_by_a_second_check`,
/// `super::tests::cited_sources_tests::a_fenced_code_block_is_left_untouched`,
/// `super::tests::cited_sources_tests::a_path_inside_a_longer_path_read_by_a_tool_is_not_real`,
/// `super::tests::media_reread_tests::a_media_path_saved_in_an_earlier_turn_is_a_resolved_citation`.
pub fn check<'a>(answer: &'a str, home: &AssistantHome, read: &[String]) -> Cow<'a, str> {
    let seen: HashSet<&str> = read.iter().flat_map(|r| path_tokens(r)).collect();
    // #12795: an approved save from an earlier turn is on disk; the root is read once, lazily.
    let root = OnceCell::new();
    let in_media = |path: &str| {
        path.starts_with(MEDIA_DIR)
            && root
                .get_or_init(|| project_root(home).ok())
                .as_deref()
                .is_some_and(|r| media_read::exists(r, path))
    };
    let missing = |path: &str| !seen.contains(path) && !in_okg(path, home) && !in_media(path);
    let mut out = String::with_capacity(answer.len());
    let mut replaced = 0;
    let mut at = 0;
    for kept in kept_spans(answer) {
        replaced += check_text(&answer[at..kept.start], &missing, &mut out);
        out.push_str(&answer[kept.clone()]);
        at = kept.end;
    }
    replaced += check_text(&answer[at..], &missing, &mut out);
    if replaced == 0 {
        return Cow::Borrowed(answer);
    }
    tracing::warn!(
        instance = %home.id(),
        replaced,
        "ask: cited paths that do not exist were replaced",
    );
    Cow::Owned(out)
}

/// The text that replaces a cited `path` that does not resolve.
/// Test: `super::tests::cited_sources_tests::a_chat_only_correction_never_cites_a_missing_file`.
pub fn conversation_note(path: &str) -> String {
    format!("{NOTE_HEAD}{path}{NOTE_TAIL}")
}

/// The spans copied unchanged, sorted and disjoint: fenced code blocks, then
/// every [`conversation_note`] outside them.
fn kept_spans(answer: &str) -> Vec<Range<usize>> {
    let mut spans = fenced(answer);
    let notes: Vec<Range<usize>> = note_pattern()
        .find_iter(answer)
        .map(|m| m.range())
        .filter(|n| !spans.iter().any(|f| f.start < n.end && n.start < f.end))
        .collect();
    spans.extend(notes);
    spans.sort_by_key(|s| s.start);
    spans
}

/// Copy `text` to `out`, replacing each link and path token `missing`
/// accepts; the count replaced.
fn check_text(text: &str, missing: &impl Fn(&str) -> bool, out: &mut String) -> usize {
    let mut replaced = 0;
    let mut at = 0;
    for link in link_pattern().captures_iter(text) {
        let (Some(whole), Some(target)) = (link.get(0), link.get(1)) else {
            continue;
        };
        replaced += check_tokens(&text[at..whole.start()], missing, out);
        match cited_path(target.as_str()) {
            Some(path) if missing(path) => {
                out.push_str(&conversation_note(path));
                replaced += 1;
            }
            _ => out.push_str(whole.as_str()),
        }
        at = whole.end();
    }
    replaced + check_tokens(&text[at..], missing, out)
}

/// Copy `text` (no links in it) to `out`, replacing each path token
/// `missing` accepts; the count replaced.
fn check_tokens(text: &str, missing: &impl Fn(&str) -> bool, out: &mut String) -> usize {
    let mut replaced = 0;
    let mut at = 0;
    for token in token_pattern().captures_iter(text) {
        let (Some(whole), Some(body)) = (token.get(0), token.get(2)) else {
            continue;
        };
        let core = trim_token(body.as_str());
        let Some(path) = cited_path(core).filter(|p| p.contains('/') && missing(p)) else {
            continue;
        };
        let ticked = token.get(1).is_some_and(|m| !m.is_empty())
            && token.get(3).is_some_and(|m| !m.is_empty());
        // Backticks go with the path; trailing punctuation stays in the text.
        let (start, end) = if ticked {
            (whole.start(), whole.end())
        } else {
            (body.start(), body.start() + core.len())
        };
        out.push_str(&text[at..start]);
        out.push_str(&conversation_note(path));
        at = end;
        replaced += 1;
    }
    out.push_str(&text[at..]);
    replaced
}

/// Every cited-path-shaped token of `text`, normalised as [`cited_path`]
/// does, so an evidence path matches only as a whole path.
fn path_tokens(text: &str) -> impl Iterator<Item = &str> {
    token_pattern()
        .captures_iter(text)
        .filter_map(|t| t.get(2))
        .filter_map(|body| cited_path(trim_token(body.as_str())))
}

/// `token` without trailing sentence punctuation.
fn trim_token(token: &str) -> &str {
    token.trim_end_matches(['.', ',', ';', ':', '!', '?'])
}

/// The path `target` cites, or `None` when it is not a cited path: a URL, or
/// no extension `okg_search` reads.
fn cited_path(target: &str) -> Option<&str> {
    if target.contains("://") && !target.starts_with(OKG_SCHEME) {
        return None;
    }
    let path = target.split('#').next().unwrap_or(target);
    let path = line_suffix_pattern()
        .find(path)
        .map_or(path, |m| &path[..m.start()]);
    let ext = Path::new(path).extension()?.to_str()?;
    EXTENSIONS
        .iter()
        .any(|e| e.eq_ignore_ascii_case(ext))
        .then_some(path)
}

/// Whether `path` names an entry under the OKG.
fn in_okg(path: &str, home: &AssistantHome) -> bool {
    let okg = home.okg_dir();
    let rel = if let Some(rest) = path.strip_prefix(OKG_SCHEME) {
        match rest.split_once('/') {
            Some((id, rest)) if id == home.id().as_str() => rest,
            _ => return false,
        }
    } else if let Ok(inside) = Path::new(path).strip_prefix(&okg) {
        return under(&okg, inside);
    } else {
        // The OKG's own log writes paths rooted at the OKG, `/sources/…`.
        path.trim_start_matches('/')
    };
    under(&okg, Path::new(rel))
}

/// Whether `rel`, with no `..` or root component, names an entry under `okg`.
fn under(okg: &Path, rel: &Path) -> bool {
    let plain = rel
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    plain && okg.join(rel).symlink_metadata().is_ok()
}

/// A markdown link; group 1 is the target, without `<>` or a title.
fn link_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r#"\[[^\]\n]*\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"\n]*")?\s*\)"#)
            .expect("link pattern is a valid static regex")
    })
}

/// A token: optional backtick (1), body (2), optional backtick (3).
fn token_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r#"(`?)([^\s`()\[\]<>"'*]+)(`?)"#)
            .expect("token pattern is a valid static regex")
    })
}

/// A [`conversation_note`] already in the text.
fn note_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        let (head, tail) = (regex::escape(NOTE_HEAD), regex::escape(NOTE_TAIL));
        Regex::new(&format!("{head}[^`\n]+{tail}")).expect("note pattern is a valid regex")
    })
}

/// A trailing `:12` or `:12-14` line reference.
fn line_suffix_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r":\d+(?:-\d+)?$").expect("line suffix pattern is a valid static regex")
    })
}
