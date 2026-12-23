//! Where an answer's suggested reply drafts are (#13525).
//!
//! Why: filter A runs over draft text only. A digest also quotes its source
//! (notification titles such as "build done", a security note in a
//! blockquote), and that text is not the owner's reply.
//! What: [`drafts_in`] reads the answer line by line. A run of blockquote
//! lines (`>`) is a draft when it sits under a heading that names a draft
//! ("### Draft reply"), or when the nearest non-blank line before or after
//! it carries the "Draft, not sent" marker. Each draft keeps the ids cited on
//! its "**For: <subject>**" line and in the digest section headed by the same
//! subject, first citation first.
//! Test: `super::super::tests::reply_drafts_tests::no_clean_draft_or_quoted_notification_in_the_corpus_is_flagged`,
//! `super::super::tests::reply_drafts_tests::each_draft_names_its_cited_messages_and_thread`.

use std::sync::LazyLock;

use regex::Regex;

/// The marker the model writes beside a draft.
const DRAFT_MARKER: &str = "draft, not sent";

/// One draft as found in an answer: its text and the ids cited for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FoundDraft {
    /// The blockquote's text, markers removed, outer blank lines dropped.
    pub(super) text: String,
    /// The cited message ids, deduplicated, in citation order.
    pub(super) ids: Vec<String>,
}

/// A draft's subject line: `**For: X**`, `**For "X"**`, `**Thread: X**`.
static SUBJECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\*\*(?:For|Thread|Re|Reply to)\b\s*:?\s*(.+?)\*\*"#).expect("static regex")
});

/// One `[id: ...]` citation; the capture may list several ids.
static CITATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[id:\s*([^\]]+)\]").expect("static regex"));

/// The drafts in `answer`, in answer order; empty when it has none.
pub(super) fn drafts_in(answer: &str) -> Vec<FoundDraft> {
    let lines: Vec<&str> = answer.lines().map(str::trim_start).collect();
    let sections = sections(&lines);
    let mut out = Vec::new();
    let mut in_draft_section = false;
    let mut subject: Option<(String, Vec<String>)> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(title) = heading(line) {
            in_draft_section = title.to_lowercase().contains("draft");
            subject = None;
            i += 1;
            continue;
        }
        if let Some(caps) = SUBJECT.captures(line) {
            let name = caps.get(1).map_or("", |m| m.as_str());
            subject = Some((normalized(name), citations(line)));
            i += 1;
            continue;
        }
        if !is_quote(line) {
            i += 1;
            continue;
        }
        let start = i;
        while i < lines.len() && is_quote(lines[i]) {
            i += 1;
        }
        if !(in_draft_section || marked(&lines, start, i)) {
            continue;
        }
        let text = unquoted(&lines[start..i]);
        if text.is_empty() {
            continue;
        }
        let mut ids = Vec::new();
        if let Some((name, own)) = &subject {
            ids.extend(own.iter().cloned());
            if let Some((_, cited)) = sections.iter().find(|(title, _)| title == name) {
                ids.extend(cited.iter().cloned());
            }
        }
        out.push(FoundDraft {
            text,
            ids: deduplicated(ids),
        });
    }
    out
}

/// The title of a markdown heading line (`#` to `######`, then a space).
fn heading(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    ((1..=6).contains(&level) && rest.starts_with(' ')).then_some(rest.trim())
}

/// Whether `line` (already left-trimmed) is a blockquote line.
fn is_quote(line: &str) -> bool {
    line.starts_with('>')
}

/// Whether the nearest non-blank line before `start` or from `end` on
/// carries [`DRAFT_MARKER`].
fn marked(lines: &[&str], start: usize, end: usize) -> bool {
    let carries = |line: &&str| line.to_lowercase().replace('*', "").contains(DRAFT_MARKER);
    let before = lines[..start].iter().rev().find(|l| !l.trim().is_empty());
    let after = lines[end..].iter().find(|l| !l.trim().is_empty());
    before.is_some_and(carries) || after.is_some_and(carries)
}

/// The text of a blockquote run: each line without its `>` and one space,
/// right-trimmed; leading and trailing blank lines dropped.
fn unquoted(run: &[&str]) -> String {
    let body: Vec<&str> = run
        .iter()
        .map(|&line| {
            let rest = line.strip_prefix('>').unwrap_or(line);
            rest.strip_prefix(' ').unwrap_or(rest).trim_end()
        })
        .collect();
    let first = body.iter().position(|l| !l.is_empty());
    let last = body.iter().rposition(|l| !l.is_empty());
    match (first, last) {
        (Some(first), Some(last)) => body[first..=last].join("\n"),
        _ => String::new(),
    }
}

/// Every id cited in `line`, in order.
fn citations(line: &str) -> Vec<String> {
    CITATION
        .captures_iter(line)
        .filter_map(|c| c.get(1))
        .flat_map(|m| m.as_str().split([',', ';', ' ']))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect()
}

/// Each heading's normalized title and the ids cited under it, up to the
/// next heading.
fn sections(lines: &[&str]) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for line in lines {
        if let Some(title) = heading(line) {
            out.push((normalized(title), Vec::new()));
        } else if let Some((_, ids)) = out.last_mut() {
            ids.extend(citations(line));
        }
    }
    out
}

/// A subject or heading title for comparison: quotes, emphasis and outer
/// space removed, lower-cased.
fn normalized(title: &str) -> String {
    title
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\u{201C}' | '\u{201D}' | '*' | '_'))
        .trim()
        .to_lowercase()
}

/// `ids` with later repeats removed.
fn deduplicated(ids: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(ids.len());
    for id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}
