//! Which backtick spans in a finding's prose quote its cited file (#10964).
//!
//! Why: both citation checks read every backtick span in a finding's
//! description and consequence as code copied from the cited file. A reviewer
//! also backtick-quotes text that is not in the file on purpose: an exploit
//! payload (`' OR '1'='1' --`), an example input, or its own proposed fix
//! (`authed = row is not None`). Both checks withheld true findings for it.
//! What: [`split_backtick_spans`] sorts each closed backtick span into a file
//! quote or an illustration. A span is an illustration only on an explicit
//! cue: a cue phrase ([`BEFORE_CUES`]) ending the prose before it in the same
//! clause, an imperative fix verb ([`CLAUSE_CUES`]) opening that clause, the
//! `new` span of a clause-opening "replace `old` with `new`", the word
//! `instead` right after it, or text equal to the finding's own
//! `suggested_replacement` or to a span its `suggestion` quotes. Absence from
//! the file never makes a span an
//! illustration; the checks still need a verified file quote to place the
//! finding.
//! Test: the `#10964` and `#13652` sections of `citation_gate_tests.rs`;
//! `citation_check_tests.rs`; `split_backtick_spans_reads_only_explicit_cues`.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use crate::models::Finding;
use crate::pipeline::citation_check::{collect_delimited, normalize};

/// Phrases that, ending the prose before a span, label it as a payload, an
/// example input or a proposed fix. Matched lowercase at a word boundary,
/// with or without a trailing `:` or `,`.
const BEFORE_CUES: &[&str] = &[
    "payload",
    "payloads",
    "attack string",
    "exploit string",
    "input such as",
    "inputs such as",
    "input like",
    "input:",
    "value such as",
    "values such as",
    "e.g.",
    "eg.",
    "for example",
    "for instance",
    "example:",
    "suggest",
    "suggests",
    "suggested",
    "suggestion:",
    "recommend",
    "replace with",
    "replace it with",
    "replace this with",
    "replaced with",
    "change to",
    "change it to",
    "should be",
    "should read",
    "should become",
    "fix:",
    "the fix is",
    "rewrite as",
    "rewrite it as",
];

/// Words that may sit between a cue and its span ("suggest using `x`",
/// "a payload such as `x`"). Any other word ends the cue's reach.
const GAP_WORDS: &[&str] = &[
    "such",
    "as",
    "like",
    "to",
    "use",
    "using",
    "a",
    "an",
    "the",
    "it",
    "with",
    "something",
];

/// The most [`GAP_WORDS`] a cue may reach across.
const MAX_GAP_WORDS: usize = 3;

/// #13652: imperative fix verbs ("…; use `x`", "Add `x`."). Each is a cue only
/// when it opens a clause ([`CLAUSE_BREAKS`]); mid-clause ("handlers use `x`")
/// the span still names code the file must hold.
const CLAUSE_CUES: &[&str] = &["use", "add", "prefer", "switch to", "wrap in"];

/// Characters that end the clause before a [`CLAUSE_CUES`] verb (#13652).
const CLAUSE_BREAKS: &[char] = &['.', ';', ':', '—', '(', '\n'];

/// A finding's backtick spans, split by what they quote (#10964).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct BacktickSpans {
    /// Spans the finding presents as code copied from its cited file.
    pub(crate) file: Vec<String>,
    /// Spans the finding labels as a payload, an example input or a fix.
    pub(crate) illustrative: Vec<String>,
}

/// Split the closed backtick spans of `text`, one of `f`'s prose fields with
/// its bracket citations already removed, into file quotes and
/// illustrations. Spans are whitespace-normalized; an unterminated trailing
/// backtick opens no span; a fenced block's language tag is dropped first
/// ([`strip_fence_info`]).
/// Test: `split_backtick_spans_reads_only_explicit_cues`,
/// `a_fenced_block_yields_its_code_without_the_language_tag`.
pub(crate) fn split_backtick_spans(f: &Finding, text: &str) -> BacktickSpans {
    let fixes = own_fixes(f);
    // #13306: "```python" left `python` at the head of the fenced span.
    let text = strip_fence_info(text);
    let segments: Vec<&str> = text.split('`').collect();
    // An even segment count means the last backtick is unmatched.
    let closed = segments.len() - usize::from(segments.len().is_multiple_of(2));
    let mut out = BacktickSpans::default();
    for i in (1..closed).step_by(2) {
        let span = normalize(segments[i]);
        if span.is_empty() {
            continue;
        }
        let after = segments.get(i + 1).copied().unwrap_or("");
        let before = segments[i - 1];
        // #13652: a clause-opening fix verb, or the `new` of "replace `old` with `new`".
        if cued_before(before)
            || clause_cued(before, i == 1)
            || replace_with(&segments, i)
            || cued_after(after)
            || fixes.contains(&span)
        {
            out.illustrative.push(span);
        } else {
            out.file.push(span);
        }
    }
    out
}

/// An info string: one language word (`python`, `rust,ignore`, `c++`) with
/// optional `key=value` or `{…}` attributes, or a lone `{…}` block (#13306).
/// Code such as `cur = f(x)` does not match, so it stays a checked fragment.
static INFO_STRING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(?:\{[^`}]*\}|[A-Za-z0-9_+#.,-]+(?:\s+(?:\{[^`}]*\}|[A-Za-z_][\w-]*=(?:"[^"]*"|'[^']*'|[^\s"'`]+)))*)$"#,
    )
    .expect("info-string regex is a valid literal")
});

/// `text` with the info string (language tag) removed from every opening
/// code-fence line: three or more backticks at the line's first non-blank
/// character, then text with no backtick that matches [`INFO_STRING_RE`]
/// (#13306). Anything else after the ticks is code and is kept.
/// Test: `a_fenced_block_yields_its_code_without_the_language_tag`,
/// `code_on_a_fence_line_stays_a_checked_span`.
fn strip_fence_info(text: &str) -> Cow<'_, str> {
    if !text.contains("```") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_start();
        let rest = body.trim_start_matches('`');
        let ticks = body.len() - rest.len();
        if ticks >= 3 && !rest.contains('`') && INFO_STRING_RE.is_match(rest.trim()) {
            out.push_str(&line[..line.len() - rest.len()]);
            if line.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    Cow::Owned(out)
}

/// The fix text the finding itself proposes: its whole `suggested_replacement`
/// and every backtick span of its `suggestion`.
fn own_fixes(f: &Finding) -> Vec<String> {
    let mut fixes = Vec::new();
    if let Some(replacement) = f.suggested_replacement.as_deref() {
        fixes.push(normalize(replacement));
    }
    collect_delimited(&f.suggestion, '`', &mut fixes);
    fixes.retain(|s| !s.is_empty());
    fixes
}

/// Whether `prose` ends with a cue, reaching back over at most
/// [`MAX_GAP_WORDS`] gap words and never across a sentence break.
fn cued_before(prose: &str) -> bool {
    let lower = prose.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    for gap in 0..=MAX_GAP_WORDS.min(words.len()) {
        let (head, skipped) = words.split_at(words.len() - gap);
        if skipped.iter().any(|w| !GAP_WORDS.contains(w)) {
            return false;
        }
        if ends_with_cue(&head.join(" ")) {
            return true;
        }
    }
    false
}

/// Whether `head` ends with a cue at a word boundary.
fn ends_with_cue(head: &str) -> bool {
    let bare = head.trim_end_matches([':', ',']);
    BEFORE_CUES.iter().any(|cue| {
        [head, bare].iter().any(|h| {
            h.strip_suffix(cue)
                .is_some_and(|rest| !rest.ends_with(|c: char| c.is_alphanumeric()))
        })
    })
}

/// Whether `prose` ends with a [`CLAUSE_CUES`] verb that opens its clause,
/// reaching back over at most [`MAX_GAP_WORDS`] gap words (#13652).
///
/// What: the verb opens a clause when only whitespace precedes it back to a
/// [`CLAUSE_BREAKS`] character, or to the start of the text when `text_start`
/// says `prose` is the text before its first span. Prose that begins right
/// after another span is mid-clause. No clause break may sit between the verb
/// and the span ("Use. `x`").
/// Test: `split_backtick_spans_reads_only_explicit_cues`.
fn clause_cued(prose: &str, text_start: bool) -> bool {
    clause_opens_with(prose, text_start, CLAUSE_CUES)
}

/// Whether `prose` ends with one of `cues` that opens its clause, under the
/// rule [`clause_cued`] states (#13652).
fn clause_opens_with(prose: &str, text_start: bool, cues: &[&str]) -> bool {
    let lower = prose.to_lowercase();
    let tokens = clause_tokens(&lower);
    for gap in 0..=MAX_GAP_WORDS.min(tokens.len()) {
        let (head, skipped) = tokens.split_at(tokens.len() - gap);
        if skipped.iter().any(|(_, w)| !GAP_WORDS.contains(w)) {
            return false;
        }
        for cue in cues {
            let n = cue.split(' ').count();
            let Some(at) = head.len().checked_sub(n) else {
                continue;
            };
            let words = &head[at..];
            if !words.iter().map(|(_, w)| *w).eq(cue.split(' ')) {
                continue;
            }
            let (start, (last_at, last)) = (words[0].0, words[n - 1]);
            let tail = &lower[last_at + last.len()..];
            let broken = tail.contains(|c: char| c != '\n' && CLAUSE_BREAKS.contains(&c));
            if !broken && opens_clause(&lower[..start], text_start) {
                return true;
            }
        }
    }
    false
}

/// The words of `text` with their byte offsets, split at whitespace and at
/// every [`CLAUSE_BREAKS`] character (#13652).
fn clause_tokens(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        let sep = c.is_whitespace() || CLAUSE_BREAKS.contains(&c);
        match (sep, start) {
            (true, Some(s)) => {
                out.push((s, &text[s..i]));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, &text[s..]));
    }
    out
}

/// Whether the text before a clause verb ends its previous clause: empty at
/// the start of the text, or ending in a [`CLAUSE_BREAKS`] character once
/// trailing spaces are dropped (#13652).
fn opens_clause(before: &str, text_start: bool) -> bool {
    let before = before.trim_end_matches(|c: char| c.is_whitespace() && c != '\n');
    if before.is_empty() {
        return text_start;
    }
    before.ends_with(CLAUSE_BREAKS)
}

/// Whether span `i` is the `new` of "replace `old` with `new`": the prose
/// before it is the word `with`, and the prose before the previous span ends
/// with a `replace` that opens its clause, as [`clause_cued`] reads a fix verb
/// (#13652). The `old` span stays a file quote; a mid-clause "replace" ("these
/// lines replace `a` with `b`") exempts no span.
/// Test: `a_mid_clause_fix_verb_before_an_absent_span_still_withholds`.
fn replace_with(segments: &[&str], i: usize) -> bool {
    i >= 3
        && segments[i - 1].trim().eq_ignore_ascii_case("with")
        && clause_opens_with(segments[i - 3], i == 3, &["replace"])
}

/// Whether the prose right after a span opens with `instead` ("use `x`
/// instead").
fn cued_after(prose: &str) -> bool {
    let lower = prose.trim_start().to_lowercase();
    lower
        .strip_prefix("instead")
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Effort;

    fn spans(text: &str) -> BacktickSpans {
        let f = Finding::new("a.py", "k", text, "", 0.5, Effort::Low);
        split_backtick_spans(&f, text)
    }

    /// #10964: only an explicit cue next to a span labels it; a cue in an
    /// earlier sentence, a cue past a non-gap word, or a span merely absent
    /// from any file stays a file quote.
    #[test]
    fn split_backtick_spans_reads_only_explicit_cues() {
        for text in [
            "a payload such as `x = 1`",
            "an input such as `x = 1`",
            "(e.g. `x = 1`)",
            "Suggest using `x = 1`.",
            "Fix: `x = 1`",
            "It should be `x = 1`.",
            "replace it with `x = 1`",
            "use `x = 1` instead.",
            // #13652: a fix verb that opens its clause.
            "Use `x = 1`.",
            "The count races; use `x = 1`.",
            "Add `x = 1`.",
            "It is unlocked. Add a `x = 1` line.",
            "Prefer `x = 1`.",
            "Racy: switch to `x = 1`.",
            "The call can throw — wrap in `x = 1`.",
            "Unguarded (use `x = 1`).",
            "Unguarded.\nUse the `x = 1` form.",
        ] {
            let s = spans(text);
            assert_eq!(s.illustrative, vec!["x = 1".to_string()], "{text}");
            assert!(s.file.is_empty(), "{text}");
        }
        for text in [
            "A payload. `x = 1` runs.",
            "The payload reaches the query via `x = 1`.",
            "`x = 1` runs.",
            "the prefix `x = 1` is instead-of-something",
            "unpayload `x = 1`",
            // #13652: a fix verb in mid-clause, or cut off by a clause break.
            "The handlers use `x = 1` first.",
            "It will add `x = 1` later.",
            "We then switch to `x = 1`.",
            "Use. `x = 1` runs.",
            "reuse `x = 1`",
        ] {
            let s = spans(text);
            assert_eq!(s.file, vec!["x = 1".to_string()], "{text}");
            assert!(s.illustrative.is_empty(), "{text}");
        }
        // #13652: in "replace `old` with `new`" only `new` is the fix; a span
        // after a previous span is mid-clause, whatever verb precedes it.
        let s = spans("Replace `x = 1` with `y = 2`.");
        assert_eq!(
            (s.file, s.illustrative),
            (vec!["x = 1".into()], vec!["y = 2".into()])
        );
        let s = spans("`x = 1` use `y = 2`; switch `z = 3` with `w = 4`.");
        assert_eq!(s.file, vec!["x = 1", "y = 2", "z = 3", "w = 4"]);
        // A mid-clause "replace" cues neither span.
        let s = spans("These lines replace `x = 1` with `y = 2` first.");
        assert_eq!(s.file, vec!["x = 1", "y = 2"]);
        assert!(s.illustrative.is_empty());
    }

    /// #13306: a fenced block yields its code as one file span; the language
    /// tag, with or without indentation or a `\r\n` line end, is in no span.
    #[test]
    fn a_fenced_block_yields_its_code_without_the_language_tag() {
        for text in [
            "Built with:\n\n```python\ncur = conn.execute(q)\n```\n\nthen run.",
            "Built with:\n  ```python\n  cur = conn.execute(q)\n  ```\n",
            "Built with:\r\n```python\r\ncur = conn.execute(q)\r\n```\r\n",
            "Built with:\n```\ncur = conn.execute(q)\n```",
        ] {
            let s = spans(text);
            assert_eq!(
                s.file,
                vec!["cur = conn.execute(q)".to_string()],
                "{text:?}"
            );
            assert!(s.illustrative.is_empty(), "{text:?}");
        }
        // An inline span that opens with three backticks is not a fence.
        assert_eq!(spans("```a``` and `b = c`").file, vec!["a", "b = c"]);
    }

    /// #13306: only an info-string-shaped token is stripped; code on the
    /// opening fence line stays in the span.
    #[test]
    fn code_on_a_fence_line_stays_a_checked_span() {
        for (info, kept) in [
            ("rust,ignore", "x = 1"),
            ("python title=\"db.py\"", "x = 1"),
            ("{.python}", "x = 1"),
            ("c++ {linenos}", "x = 1"),
            ("cur = fabricated(x)", "cur = fabricated(x) x = 1"),
            ("foo()", "foo() x = 1"),
        ] {
            let s = spans(&format!("See:\n```{info}\nx = 1\n```\n"));
            assert_eq!(s.file, vec![kept.to_string()], "{info:?}");
        }
    }

    /// #10964: a span equal to the finding's own proposed fix is a fix.
    #[test]
    fn a_span_equal_to_the_findings_own_fix_is_illustrative() {
        let mut f = Finding::new("a.py", "k", "", "use `x = 2`", 0.5, Effort::Low);
        f.suggested_replacement = Some("authed = row is not None".to_string());
        let s = split_backtick_spans(&f, "`authed = row is not None` and `x = 2` and `x = 1`");
        assert_eq!(s.illustrative, vec!["authed = row is not None", "x = 2"]);
        assert_eq!(s.file, vec!["x = 1"]);
    }
}
