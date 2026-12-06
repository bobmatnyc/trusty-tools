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
//! What, the whole rule (fenced code blocks are never changed):
//! - A link into the instance's `okg/sources/` stays a citation unless the
//!   answer presents it as the produced or editable artifact: its context
//!   (its sentence, plus the line before when that line ends in `:` and the
//!   link opens its line) or a markdown link's text carries a creation, save
//!   or edit claim,
//!   or it names an artifact (canvas, outline, draft, document, "your file",
//!   "edit here", "editable"). Such a markdown
//!   link keeps its text, loses its target and gets [`source_label`]; such a
//!   bare or `<…>` `file://` URL becomes [`bare_source_label`]. Targets are
//!   read as `file://` URLs, absolute paths, OKG-rooted `/sources/…` paths,
//!   paths relative to the OKG or the home, `okg://<id>/sources/…`, and the
//!   decoded `file=` value of the same-origin editor route (`/docs?file=…`). A `file://`
//!   URL inside a markdown link is left to the link rule.
//! - A creation or save claim is the assistant's own: "I"/"we" with a
//!   create/save verb and an artifact object or `it`/`this` ([`CLAIM_SELF`]:
//!   "I created the canvas", "I've saved it"). On a create/save request
//!   ([`CREATE_REQUEST`]) object-led, passive and reopen-offer forms count
//!   too ([`CLAIM_ON_REQUEST`]: "Created the canvas", "the file has been
//!   saved", "you can reopen this in your editor"). A claim is kept only when
//!   the turn's tool-call log ([`ToolCallRecord`], #12830) holds a successful
//!   call of a tool that writes ([`writes`]). Otherwise the first claim's
//!   sentence becomes [`CANNOT_SAVE`] and later claim sentences are dropped;
//!   the rest of the answer, an outline included, is kept.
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

/// The artifact nouns a claim names (see [`claim_pattern`]).
const NOUNS: &str = r"canvas(?:es)?|files?|docs?|documents?|pages?|cop(?:y|ies)|spreadsheets?|sheets?|decks?|outlines?|drafts?|notes?|versions?";

/// #12841 review: the assistant's own claim — "I"/"we", a create/save verb,
/// then an artifact or `it`/`this`/`that`/`them` ("I've created the canvas").
static CLAIM_SELF: LazyLock<Regex> = LazyLock::new(|| {
    claim_pattern(
        r"\b(?:I|we)(?:['’]ve|\s+have)?(?:\s+(?:now|just|already|also|successfully|gone\s+ahead\s+and|went\s+ahead\s+and))*\s+(?:created|saved|stored|uploaded|made)\s+(?:you\s+)?(?:it|this|that|them|(?:a|an|the|your|this|that|my|our)\s+(?:[\w'-]+\s+){0,3}?(?:NOUNS))\b",
    )
});

/// Forms that count only on a create/save request: object-led ("Created the
/// canvas"), passive ("the file has been saved") and an offer to reopen,
/// find or continue a saved item ("You can reopen this in your editor").
static CLAIM_ON_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    claim_pattern(
        r"\b(?:created|saved|made)\s+(?:the|a|an|your|this|that)\s+(?:[\w'-]+\s+){0,2}?(?:NOUNS)\b|\b(?:NOUNS)\s+(?:has|have)\s+(?:now\s+)?been\s+(?:created|saved|made|stored|uploaded)\b|\byou(?:\s+can|['’]ll\s+be\s+able\s+to|\s+will\s+be\s+able\s+to)\s+(?:now\s+|later\s+|always\s+|also\s+)?(?:re-?open\b|(?:find|continue(?:\s+editing)?|access|pick\s+up)\s+(?:it|this|that|them|the\s+[\w-]+)\s+(?:later|anytime|again|in\s+(?:your|the)\s+[\w-]+))",
    )
});

/// A question asking to create, build or save an artifact.
pub static CREATE_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    claim_pattern(
        r"\b(?:create|make|build|prepare|draft|save|write|generate|set\s+up|give\s+me|turn)\b[^.?!\n]{0,80}?\b(?:NOUNS)\b|\b(?:save|reopen)\b",
    )
});

/// `pattern`, case-insensitive, with `NOUNS` replaced by [`NOUNS`].
fn claim_pattern(pattern: &str) -> Regex {
    Regex::new(&format!("(?i){}", pattern.replace("NOUNS", NOUNS))).expect("static regex")
}

/// An edit claim or an offer to edit: "I've updated", "you can edit",
/// "edit it here", "editable".
static EDIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:I|we)(?:['’]ve|\s+have)?\s+(?:edited|updated|revised|changed)\b|\byou\s+can\s+(?:now\s+)?(?:edit|open\s+and\s+edit|reopen|update)\b|\bedit\s+(?:it\s+)?here\b|\beditable\b",
    )
    .expect("static regex")
});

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

/// Leading indentation and a list marker, kept when a sentence is replaced.
static LINE_LEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[ \t]*(?:(?:[-*+]|\d+[.)]|>)[ \t]+)?").expect("static regex"));

/// A trailing `:12` or `:12-14` line reference.
static LINE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r":\d+(?:-\d+)?$").expect("static regex"));

/// `answer` with source links relabelled and unbacked claims replaced;
/// borrowed when nothing changed.
///
/// Why: the one call site in the ask engine, after the turn has run, so a
/// plain ask and a thread ask both get it (#12841).
/// What: relabels links into `okg/sources/` ([`source_label`]), then, unless
/// `calls` holds a successful [`writes`] call, replaces claim sentences with
/// [`CANNOT_SAVE`]. Logs the counts, never the answer.
/// Test: `super::tests::artifact_claims_tests::a_creation_claim_without_a_write_call_is_replaced`,
/// `super::tests::artifact_claims_tests::a_link_into_the_okg_sources_is_not_presented_as_an_artifact`,
/// `super::tests::artifact_claims_tests::a_claim_is_kept_only_when_a_write_call_succeeded`,
/// `super::tests::artifact_claims_tests::claim_variants_are_caught_and_plain_text_is_not`,
/// `super::tests::artifact_claims_tests::ordinary_prose_is_not_a_claim`,
/// `super::tests::artifact_claims_tests::a_link_after_a_canvas_intro_is_relabelled`,
/// `super::tests::artifact_claims_tests::a_file_url_inside_a_markdown_link_is_left_to_the_link_rule`,
/// `super::tests::artifact_claims_tests::the_final_answer_after_writing_settle_is_checked`.
pub fn checked<'a>(
    answer: &'a str,
    home: &AssistantHome,
    question: &str,
    calls: &[ToolCallRecord],
) -> Cow<'a, str> {
    let request = CREATE_REQUEST.is_match(question);
    let mut links = 0;
    // #12841 round 2: a source link is relabelled only where it is presented
    // as the artifact; a plain citation stays a link.
    let text = rewrite(answer, &LINK, |c, at, all| {
        // #12841 review: the same context check as a bare URL, plus the text.
        let context = format!("{} {}", context(all, at), &c[2]);
        if !(claims_or_offers(&context, request) || ARTIFACT.is_match(&context)) {
            return None;
        }
        let rel = source_rel(&c[3], home)?;
        links += 1;
        Some(format!("{} {}", &c[2], source_label(&rel)))
    });
    let text = rewrite(&text, &FILE_URL, |c, at, all| {
        // #12841 review: a URL inside a markdown link is the link rule's.
        if LINK
            .find_iter(all)
            .any(|l| l.start() <= at.start && at.end <= l.end())
        {
            return None;
        }
        let context = context(all, at);
        if !(claims_or_offers(&context, request) || ARTIFACT.is_match(&context)) {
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
        replace_claims(&text, request)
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

/// What replaces a bare `file://` URL into the source `rel`.
/// Test: `super::tests::artifact_claims_tests::a_link_into_the_okg_sources_is_not_presented_as_an_artifact`.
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

/// Whether `context` carries a creation or save claim (the request-only
/// forms on a create/save `request`), or an edit claim or offer.
fn claims_or_offers(context: &str, request: bool) -> bool {
    CLAIM_SELF.is_match(context)
        || (request && CLAIM_ON_REQUEST.is_match(context))
        || EDIT.is_match(context)
}

/// The claim spans of `text`, sorted: [`CLAIM_SELF`], and on a create/save
/// `request` [`CLAIM_ON_REQUEST`] too.
fn claim_spans(text: &str, request: bool) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = CLAIM_SELF.find_iter(text).map(|m| m.range()).collect();
    if request {
        spans.extend(CLAIM_ON_REQUEST.find_iter(text).map(|m| m.range()));
    }
    spans.sort_by_key(|s| s.start);
    spans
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

/// `text` with each claim sentence outside fenced code replaced: the first
/// by [`CANNOT_SAVE`] (unless `text` already says it), the rest dropped.
fn replace_claims(text: &str, request: bool) -> (Cow<'_, str>, usize) {
    let fences = fenced(text);
    let mut sentences: Vec<Range<usize>> = Vec::new();
    for m in claim_spans(text, request) {
        if overlaps(&fences, &m) || sentences.last().is_some_and(|s| m.start < s.end) {
            continue;
        }
        sentences.push(sentence_of(text, m));
    }
    if sentences.is_empty() {
        return (Cow::Borrowed(text), 0);
    }
    let mut said = text.contains(CANNOT_SAVE);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for span in &sentences {
        out.push_str(&text[at..span.start]);
        at = span.end;
        if said {
            // A dropped sentence takes one following space with it.
            at += usize::from(text[at..].starts_with(' '));
        } else {
            out.push_str(CANNOT_SAVE);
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
/// Test: `super::tests::artifact_claims_tests::an_editor_route_to_a_source_file_is_relabelled`.
fn source_rel(target: &str, home: &AssistantHome) -> Option<String> {
    let okg = home.okg_dir();
    // #12841 review: an editor route opens the path in its `file=` value.
    // Only the same-origin route opens it; `writing::settle` makes a hosted one relative.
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
