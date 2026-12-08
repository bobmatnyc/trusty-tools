//! Artifact claims: an ask answer never claims a file it did not make, and
//! never offers an ingested source as one (#12841).
//!
//! Why: asked to "create a review canvas" from a meeting note, a model
//! answered "I created the review canvas" with a `file://` link to
//! `okg/sources/meeting.md`, the OKG's ingest copy. The ask path has no write
//! tool, so nothing was made, and the link offered a read-only source as the
//! result. Prompt wording does not bind a model, so the engine checks the
//! answer itself.
//!
//! What, the whole rule (Architect ruling, option (b)). Fenced code, inline
//! code and quoted text are never changed and never count as a claim.
//! - A claim ([`CLAIM`]) is first-person only: `I` or `we`, optional
//!   `have`/`'ve`, `created` or `saved`, then `the`/`your`/`a`, then up to
//!   three words and an artifact noun (canvas, outline, draft, document, doc,
//!   file, page, note, agenda, brief, plan, report, summary). Nothing else is
//!   a claim. A claim is kept only when the turn's tool-call log
//!   ([`ToolCallRecord`], #12830) holds a successful call of a tool that
//!   writes ([`writes`]). Otherwise the first claim's sentence becomes
//!   [`CANNOT_SAVE`] and later claim sentences are dropped; the rest of the
//!   answer, an outline included, is kept.
//! - An editor route (`/docs?file=…`, markdown link or bare) whose decoded
//!   `file=` value is under the instance's `okg/sources/` is always
//!   relabelled: the editor would open a read-only ingest copy.
//! - Any other link into `okg/sources/` (markdown, bare or `<…>` `file://`)
//!   is relabelled only when a markdown link's text names an artifact
//!   ([`ARTIFACT`]) or the link sits in a claim sentence (its sentence, plus
//!   the line before when that line ends in `:` and the link opens its line).
//!   Otherwise it stays a citation. Targets are read as `file://` URLs,
//!   absolute paths, OKG-rooted `/sources/…` paths, paths relative to the OKG
//!   or the home, and `okg://<id>/sources/…`.
//! - A relabelled markdown link keeps its text, loses its target and gets
//!   [`source_label`]; a bare URL or route becomes [`bare_source_label`]. A
//!   URL inside a markdown link is left to the link rule.
//! - Neither replacement matches the rule again, so checking a checked answer
//!   changes nothing.
//!
//! Test: `super::tests::artifact_claims_tests` — the whole module.

use std::borrow::Cow;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use regex::{Captures, Regex};

use super::live_state::{ToolCallRecord, fenced};
use super::okg_docs::EDITOR_ROUTE;
use crate::assistants::AssistantHome;

/// What replaces an unbacked creation or save claim.
pub const CANNOT_SAVE: &str = "I cannot create or save files or canvases from this ask: my \
     tools here are read-only, so nothing was created or saved.";

/// The OKG directory holding ingested source copies.
const SOURCES_DIR: &str = "sources";

/// Tool-name words that mark a tool able to make or save something.
const WRITE_VERBS: &[&str] = &[
    "create", "write", "save", "upload", "insert", "append", "put", "make", "copy",
];

/// The artifact nouns a [`CLAIM`] ends in, as one regex alternation; #12832:
/// shared with `save_claims`, which checks them on a turn that saved a file.
pub(super) const CLAIM_NOUNS: &str = "canvas(?:es)?|outlines?|drafts?|documents?|docs?|files?|\
     pages?|notes?|agendas?|briefs?|plans?|reports?|summary|summaries";

/// #12841 option (b): the assistant's own claim, and nothing else: "I
/// created the review canvas", "We've saved your outline".
static CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?:I|we)(?:['’]ve|\s+have)?\s+(?:created|saved)\s+(?:the|your|a)\s+(?:[\w'-]+\s+){{0,3}}?(?:{CLAIM_NOUNS})\b",
    ))
    .expect("static regex")
});

/// Inline code and quoted text: not the assistant's own words.
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"`[^`\n]*`|"[^"\n]*"|“[^”\n]*”"#).expect("static regex"));

/// Link text naming an artifact the reply could claim it produced.
static ARTIFACT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:canvas(?:es)?|outlines?|drafts?|documents?|your\s+file|edit\s+(?:it\s+)?here|editable)\b",
    )
    .expect("static regex")
});

/// A markdown link or image: `!` (1), text (2), target (3).
static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(!?)\[([^\]\n]*)\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"\n]*")?\s*\)"#)
        .expect("static regex")
});

/// A bare or angle-bracketed `file://` URL, without trailing punctuation.
static FILE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<?(file://[^\s<>()\[\]"'`]*[^\s<>()\[\]"'`.,;:!?])>?"#).expect("static regex")
});

/// A bare or angle-bracketed editor route, without trailing punctuation.
static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"<?({}[^\s<>()\[\]"'`]*[^\s<>()\[\]"'`.,;:!?])>?"#,
        regex::escape(EDITOR_ROUTE)
    ))
    .expect("static regex")
});

/// Leading indentation and a list marker, kept when a sentence is replaced.
static LINE_LEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[ \t]*(?:(?:[-*+]|\d+[.)]|>)[ \t]+)?").expect("static regex"));

/// A trailing `:12` or `:12-14` line reference.
static LINE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r":\d+(?:-\d+)?$").expect("static regex"));

/// `answer` with source links relabelled and unbacked claims replaced;
/// borrowed when nothing changed.
///
/// Why: runs on the final answer, after `writing::settle`, on a plain ask
/// and a thread ask (#12841).
/// What: relabels source links and editor routes (see the module docs), then,
/// unless `calls` holds a successful [`writes`] call, replaces claim
/// sentences with [`CANNOT_SAVE`]. Logs the counts, never the answer.
/// Test: `super::tests::artifact_claims_tests::a_creation_claim_without_a_write_call_is_replaced`,
/// `super::tests::artifact_claims_tests::a_link_into_the_okg_sources_is_not_presented_as_an_artifact`,
/// `super::tests::artifact_claims_tests::a_claim_is_kept_only_when_a_write_call_succeeded`,
/// `super::tests::artifact_claims_tests::claim_variants_are_caught_and_plain_text_is_not`,
/// `super::tests::artifact_claims_tests::ordinary_prose_is_not_a_claim`,
/// `super::tests::artifact_claims_tests::an_editor_route_to_a_source_file_is_always_relabelled`,
/// `super::tests::artifact_claims_tests::a_neutral_source_citation_stays_a_link`,
/// `super::tests::artifact_claims_tests::a_file_url_inside_a_markdown_link_is_left_to_the_link_rule`,
/// `super::tests::artifact_claims_tests::the_final_answer_after_writing_settle_is_checked`.
pub fn checked<'a>(
    answer: &'a str,
    home: &AssistantHome,
    calls: &[ToolCallRecord],
) -> Cow<'a, str> {
    checked_with(answer, home, calls, CANNOT_SAVE)
}

/// [`checked`] with `notice` in place of [`CANNOT_SAVE`]; an answer that
/// already holds `notice` gets no second one (#12832 D1: after a failed
/// `save_markdown`, the one notice never denies the tool).
/// Test: `super::tests::save_markdown_tests::a_failed_save_shows_one_notice_that_never_denies_the_tool`.
pub fn checked_with<'a>(
    answer: &'a str,
    home: &AssistantHome,
    calls: &[ToolCallRecord],
    notice: &str,
) -> Cow<'a, str> {
    let mut links = 0;
    let text = rewrite(answer, &LINK, |c, at, all| {
        let rel = source_rel(&c[3], home)?;
        // #12841 option (b): a route always; another link only when presented.
        let presented =
            c[3].starts_with(EDITOR_ROUTE) || ARTIFACT.is_match(&c[2]) || claims(&context(all, at));
        if !presented {
            return None;
        }
        links += 1;
        Some(format!("{} {}", &c[2], source_label(&rel)))
    });
    let text = rewrite(&text, &FILE_URL, |c, at, all| {
        if in_link(all, &at) || !claims(&context(all, at.clone())) {
            return None;
        }
        let rel = source_rel(&c[1], home)?;
        links += 1;
        Some(bare_source_label(&rel))
    });
    let text = rewrite(&text, &ROUTE, |c, at, all| {
        // #12841 option (b): a bare route opens the file in the editor.
        let glued = all[..at.start]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_alphanumeric() || "/:.-_".contains(ch));
        if glued || in_link(all, &at) {
            return None;
        }
        let rel = source_rel(&c[1], home)?;
        links += 1;
        Some(bare_source_label(&rel))
    });
    let backed = calls.iter().any(|c| c.ok && writes(&c.name));
    let (text, claims) = if backed {
        (text, 0)
    } else {
        replace_claims(&text, notice)
    };
    if links == 0 && claims == 0 {
        return Cow::Borrowed(answer);
    }
    tracing::warn!(
        instance = %home.id(),
        links,
        claims,
        "ask: source links relabelled and unbacked creation claims replaced",
    );
    Cow::Owned(text.into_owned())
}

/// The note after a link's text when its target is the source `rel`.
/// Test: `super::tests::artifact_claims_tests::a_link_into_the_okg_sources_is_not_presented_as_an_artifact`.
pub fn source_label(rel: &str) -> String {
    format!("(the ingested source `{rel}`, read-only)")
}

/// What replaces a bare `file://` URL or editor route into the source `rel`.
/// Test: `super::tests::artifact_claims_tests::an_editor_route_to_a_source_file_is_always_relabelled`.
pub fn bare_source_label(rel: &str) -> String {
    format!("the ingested source `{rel}` (read-only)")
}

/// Whether the tool `name` can make or save something: a name word starting
/// with a [`WRITE_VERBS`] verb. #12841 review: `propose_handoff` is not one;
/// a proposal makes no canvas (its wording is `handoff_claims`').
/// Test: `super::tests::artifact_claims_tests::a_claim_is_kept_only_when_a_write_call_succeeded`.
pub fn writes(name: &str) -> bool {
    let bare = name
        .rsplit("__")
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase();
    // #12832 (F1): a read of a saved file saves nothing, though `saved` starts with `save`.
    if bare == super::read_saved::READ_SAVED_MARKDOWN_TOOL_NAME {
        return false;
    }
    bare.split(['_', '-', '.'])
        .any(|word| WRITE_VERBS.iter().any(|v| word.starts_with(v)))
}

/// `text` with every `re` match outside fenced code that `with` answers
/// replaced by the answer; borrowed when none is.
fn rewrite<'a>(
    text: &'a str,
    re: &Regex,
    mut with: impl FnMut(&Captures, Range<usize>, &str) -> Option<String>,
) -> Cow<'a, str> {
    let fences = fenced(text);
    let mut out = String::new();
    let mut at = 0;
    let mut changed = false;
    for caps in re.captures_iter(text) {
        let Some(whole) = caps.get(0) else { continue };
        if overlaps(&fences, &whole.range()) {
            continue;
        }
        if let Some(new) = with(&caps, whole.range(), text) {
            out.push_str(&text[at..whole.start()]);
            out.push_str(&new);
            at = whole.end();
            changed = true;
        }
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[at..]);
    Cow::Owned(out)
}

/// Whether `at` lies inside a markdown link of `text`.
fn in_link(text: &str, at: &Range<usize>) -> bool {
    LINK.find_iter(text)
        .any(|l| l.start() <= at.start && at.end <= l.end())
}

/// Whether `text` holds a [`CLAIM`] outside quotes and code.
fn claims(text: &str) -> bool {
    !claim_spans(text).is_empty()
}

/// The [`CLAIM`] spans of `text` outside fenced code, inline code and quoted
/// text.
fn claim_spans(text: &str) -> Vec<Range<usize>> {
    let mut skip = fenced(text);
    skip.extend(QUOTED.find_iter(text).map(|m| m.range()));
    CLAIM
        .find_iter(text)
        .map(|m| m.range())
        .filter(|m| !overlaps(&skip, m))
        .collect()
}

/// The words around the link at `link` that present it, the link removed:
/// its sentence, and when the link opens its sentence, the last sentence of
/// the nearest non-blank line before it if that line ends in `:`.
fn context(text: &str, link: Range<usize>) -> String {
    let sentence = sentence_of(text, link.clone());
    let mut out = format!(
        "{} {}",
        &text[sentence.start..link.start],
        &text[link.end..sentence.end]
    );
    let line_start = text[..link.start].rfind('\n').map_or(0, |i| i + 1);
    let lead = LINE_LEAD
        .find(&text[line_start..link.start])
        .map_or(0, |m| m.end());
    if line_start + lead == link.start
        && let Some(intro) = text[..line_start]
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(str::trim_end)
            .filter(|l| l.ends_with(':'))
    {
        let from = sentence_ends(intro)
            .filter(|&e| e < intro.len())
            .last()
            .unwrap_or(0);
        out.insert_str(0, &intro[from..]);
    }
    out
}

/// `text` with each claim sentence replaced: the first by `notice`
/// ([`CANNOT_SAVE`] unless #12832's caller names another; none when `text`
/// already says it), the rest dropped.
fn replace_claims<'t>(text: &'t str, notice: &str) -> (Cow<'t, str>, usize) {
    let mut sentences: Vec<Range<usize>> = Vec::new();
    for m in claim_spans(text) {
        if sentences.last().is_some_and(|s| m.start < s.end) {
            continue;
        }
        sentences.push(sentence_of(text, m));
    }
    if sentences.is_empty() {
        return (Cow::Borrowed(text), 0);
    }
    let mut said = text.contains(notice);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for span in &sentences {
        out.push_str(&text[at..span.start]);
        at = span.end;
        if said {
            // A dropped sentence takes one following space with it.
            at += usize::from(text[at..].starts_with(' '));
        } else {
            out.push_str(notice);
            said = true;
        }
    }
    out.push_str(&text[at..]);
    (Cow::Owned(out), sentences.len())
}

/// The sentence around `claim`, within its line: from the previous sentence
/// end (or the line start after any list marker) through the next `.`, `!`
/// or `?` followed by a space (or the line end).
fn sentence_of(text: &str, claim: Range<usize>) -> Range<usize> {
    let line_start = text[..claim.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[claim.end..]
        .find('\n')
        .map_or(text.len(), |i| claim.end + i);
    let lead = LINE_LEAD
        .find(&text[line_start..claim.start])
        .map_or(0, |m| m.end());
    let before = &text[line_start..claim.start];
    let start = sentence_ends(before).last().map_or(line_start + lead, |e| {
        let gap = before[e..].len() - before[e..].trim_start().len();
        line_start + e + gap
    });
    let after = &text[claim.end..line_end];
    let end = sentence_ends(after)
        .next()
        .map_or(line_end, |e| claim.end + e);
    start..end
}

/// Byte offsets just past each sentence end (`.`, `!` or `?` followed by
/// whitespace or the end of `text`), excluding the whitespace.
fn sentence_ends(text: &str) -> impl Iterator<Item = usize> + '_ {
    let bytes = text.as_bytes();
    (0..bytes.len()).filter_map(move |i| {
        let end = matches!(bytes[i], b'.' | b'!' | b'?')
            && bytes.get(i + 1).is_none_or(|b| b.is_ascii_whitespace());
        end.then_some(i + 1)
    })
}

/// Whether `span` overlaps any of `fences`.
fn overlaps(fences: &[Range<usize>], span: &Range<usize>) -> bool {
    fences
        .iter()
        .any(|f| f.start < span.end && span.start < f.end)
}

/// The `sources/…` path `target` names under `home`'s OKG, or `None` when it
/// names nothing there (another URL scheme, another directory).
/// Test: `super::tests::artifact_claims_tests::an_editor_route_to_a_source_file_is_always_relabelled`.
fn source_rel(target: &str, home: &AssistantHome) -> Option<String> {
    let okg = home.okg_dir();
    // #12841 review: an editor route opens the path in its `file=` value.
    let routed = target
        .strip_prefix(EDITOR_ROUTE)
        .map(|value| percent_decode(value.split(['&', '#']).next().unwrap_or(value)));
    let target = routed.as_deref().unwrap_or(target);
    let target = target.split(['#', '?']).next().unwrap_or(target);
    let target = LINE_SUFFIX
        .find(target)
        .map_or(target, |m| &target[..m.start()]);
    let candidates: Vec<PathBuf> = if let Some(rest) = target.strip_prefix("file://") {
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        vec![PathBuf::from(percent_decode(rest))]
    } else if let Some(rest) = target.strip_prefix("okg://") {
        // Any instance's `sources/` is an ingest copy, never an artifact.
        let (_, rel) = rest.split_once('/')?;
        vec![okg.join(rel)]
    } else if target.contains("://") {
        return None;
    } else if let Some(rooted) = target.strip_prefix('/') {
        // An absolute path, or an OKG-rooted `/sources/…` one.
        vec![PathBuf::from(target), okg.join(rooted)]
    } else {
        vec![okg.join(target), home.path().join(target)]
    };
    candidates.iter().find_map(|path| under_sources(&okg, path))
}

/// `path`'s place under `okg/sources/` as `sources/…`, compared lexically
/// and, when both exist, after resolving symlinks.
fn under_sources(okg: &Path, path: &Path) -> Option<String> {
    let inside = normalize(path)
        .strip_prefix(normalize(okg))
        .map(Path::to_path_buf)
        .ok()
        .or_else(|| {
            let real = std::fs::canonicalize(path).ok()?;
            let okg = std::fs::canonicalize(okg).ok()?;
            real.strip_prefix(okg).map(Path::to_path_buf).ok()
        })?;
    let mut parts = inside.components();
    let first = parts.next()?;
    let rest = parts.as_path();
    (first.as_os_str() == SOURCES_DIR && !rest.as_os_str().is_empty()).then(|| {
        format!(
            "{SOURCES_DIR}/{}",
            rest.to_string_lossy().replace('\\', "/")
        )
    })
}

/// `path` with `.` dropped and each `..` removing the component before it.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `text` with each `%XX` escape decoded; `text` unchanged when the result
/// is not UTF-8.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}
