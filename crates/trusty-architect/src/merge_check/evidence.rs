//! Does a closed issue's closing evidence cover every acceptance criterion?
//!
//! Why: a verify task may clear only on evidence for each criterion (#14154),
//! and issue text is untrusted. The match is plain text work with fixed bounds:
//! nothing here runs the text or passes it to a shell or a model, and every
//! doubt answers "not covered".
//! What: [`criteria`] reads the one `Acceptance criteria` list of an issue
//! body. [`uncovered`] walks the closing comments and returns the criteria
//! without evidence. A row (list item, table row or line) belongs to criterion
//! N when it starts with `AC N` / `criterion N`, is item N of a numbered list
//! under an `Acceptance criteria` heading, or repeats the criterion's whole
//! text. It counts when it cites a reference ([`has_evidence`]) that the
//! criterion itself does not hold, and carries no word of [`DOUBT`]. The
//! latest row of a criterion decides, and a failure word in a later comment
//! withdraws everything.
//! Test: `full_evidence_clears_the_task`,
//! `closed_without_evidence_for_each_criterion_keeps_its_task`,
//! `unreadable_criteria_keep_the_task_and_mark_it_for_a_person` (tests/merge_check.rs).

use crate::il::evidence::has_evidence;

/// The longest issue body or comment that is read; a longer one is not cut, it is refused.
pub(crate) const MAX_TEXT: usize = 65_536;
/// The most criteria one issue may state (TICKETING.md allows four).
const MAX_CRITERIA: usize = 20;

/// Words that say a check failed.
const FAILED: [&str; 5] = ["fail", "failed", "fails", "failing", "failure"];
/// Words that make a row no evidence: undone, narrowed or put off.
const DOUBT: [&str; 34] = [
    "not",
    "cannot",
    "didn",
    "doesn",
    "isn",
    "wasn",
    "couldn",
    "won",
    "unverified",
    "untested",
    "unmet",
    "unchecked",
    "pending",
    "todo",
    "tbd",
    "skipped",
    "partial",
    "partially",
    "deferred",
    "only",
    "except",
    "excluding",
    "blocked",
    "incomplete",
    "missing",
    "without",
    "outstanding",
    "assumed",
    "later",
    "narrowed",
    "waived",
    "awaiting",
    "awaits",
    "follow",
];

/// One list item, table row or line of a text.
struct Row {
    /// The number of a `N.` / `N)` item.
    number: Option<usize>,
    /// A list item (against a plain line).
    item: bool,
    /// Under an `Acceptance criteria` heading or label.
    in_section: bool,
    /// An unticked `[ ]` box.
    unticked: bool,
    text: String,
}

/// A list marker: the item's number, if any, and its text.
fn marker(line: &str) -> Option<(Option<usize>, &str)> {
    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(m) {
            return Some((None, rest));
        }
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let rest = line.get(digits..)?;
    let body = rest
        .strip_prefix(". ")
        .or_else(|| rest.strip_prefix(") "))?;
    let n = line.get(..digits)?.parse().ok()?;
    Some((Some(n), body))
}

/// An `Acceptance criteria` heading, or that label at the start of a line ending in `:`.
fn is_section(line: &str) -> bool {
    let bare = line.trim_matches(|c: char| c == '#' || c == '*' || c == '_' || c.is_whitespace());
    let label = bare.to_lowercase().starts_with("acceptance criteria");
    label
        && (line.starts_with('#')
            || bare.trim_end_matches(['*', '_']).ends_with(':')
            || line.starts_with("**"))
}

/// The rows of `text`; code fences and `>` quotes are left out.
fn rows(text: &str) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    // `attach`: the last row is a list item that a wrapped line may continue.
    let (mut fence, mut section, mut gap, mut attach) = (false, false, true, false);
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            (fence, attach) = (!fence, false);
            continue;
        }
        if fence || line.starts_with('>') {
            continue;
        }
        if line.is_empty() {
            gap = true;
            continue;
        }
        if is_section(line) || line.starts_with('#') {
            (section, attach) = (is_section(line), false);
            continue;
        }
        let found = marker(line);
        // Indented text, a nested item or a wrapped line belongs to the item above it.
        let nested = raw.starts_with("  ") || raw.starts_with('\t');
        let wrapped = !gap && found.is_none();
        gap = false;
        if attach
            && (nested || wrapped)
            && let Some(last) = out.last_mut()
        {
            last.text.push(' ');
            last.text.push_str(line);
            continue;
        }
        attach = found.is_some();
        let (number, body) = found.unwrap_or((None, line));
        let body = body.trim();
        let ticked = ["[x]", "[X]"].iter().find_map(|t| body.strip_prefix(t));
        let open = body.strip_prefix("[ ]");
        out.push(Row {
            number,
            item: found.is_some(),
            in_section: section,
            unticked: open.is_some(),
            text: ticked.or(open).unwrap_or(body).trim().to_owned(),
        });
    }
    out
}

/// The acceptance criteria of an issue body, in order.
///
/// Why: a list read short would let an issue close on part of its criteria.
/// What: the list items under the one `Acceptance criteria` heading or label.
/// No list, two lists, a second list in the same section, more than
/// [`MAX_CRITERIA`] items or an oversized body is an error, never a guess.
/// Test: `unreadable_criteria_keep_the_task_and_mark_it_for_a_person`,
/// `criteria_are_read_whole_or_refused`.
pub(crate) fn criteria(body: &str) -> Result<Vec<String>, &'static str> {
    if body.len() > MAX_TEXT {
        return Err("the issue body is too long to read");
    }
    let sections = body.lines().filter(|l| is_section(l.trim())).count();
    if sections != 1 {
        return Err("no single acceptance criteria list");
    }
    let mut out = Vec::new();
    let mut ended = false;
    for row in rows(body).into_iter().filter(|r| r.in_section) {
        if !row.item {
            ended = ended || !out.is_empty();
            continue;
        }
        if ended {
            return Err("the acceptance criteria are split over two lists");
        }
        if words(&row.text).is_empty() {
            return Err("an acceptance criterion is empty");
        }
        out.push(row.text);
    }
    match out.len() {
        0 => Err("no acceptance criteria list items"),
        n if n > MAX_CRITERIA => Err("too many acceptance criteria"),
        _ => Ok(out),
    }
}

/// The alphanumeric words of `s`, lower case, with their byte ranges.
fn words(s: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices().chain([(s.len(), ' ')]) {
        match (c.is_alphanumeric(), start) {
            (true, None) => start = Some(i),
            (false, Some(a)) => {
                out.push((s[a..i].to_lowercase(), a, i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// `text` without the whole criterion, when it repeats every word of it in order.
fn without_criterion(text: &str, criterion: &str) -> Option<String> {
    let (have, want) = (words(text), words(criterion));
    let at = have
        .windows(want.len().max(1))
        .position(|w| w.iter().map(|x| &x.0).eq(want.iter().map(|x| &x.0)))?;
    let (from, to) = (have[at].1, have[at + want.len() - 1].2);
    Some(format!("{} {}", &text[..from], &text[to..]))
}

/// The criterion number a row starts with: `AC2: ..`, `| AC 2 | ..`, `Criterion 2 - ..`.
fn label(text: &str) -> Option<(usize, &str)> {
    let t =
        text.trim_start_matches(|c: char| c == '|' || c == '*' || c == '_' || c.is_whitespace());
    let low = t.to_ascii_lowercase();
    let head = ["acceptance criterion", "criterion", "ac"]
        .iter()
        .find(|h| low.starts_with(**h))?
        .len();
    let rest = t[head..].trim_start_matches([' ', '-', '#']);
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let n = rest[..digits].parse().ok()?;
    let tail = &rest[digits..];
    // `AC1-2`, `AC1/2` and `AC1, AC2` name more than one criterion.
    let mut next = tail.chars();
    let one = match (next.next(), next.next()) {
        (Some('-'), Some(c)) => !c.is_ascii_digit(),
        (Some('/' | ',' | '&'), _) => false,
        (Some(c), _) => !c.is_alphanumeric(),
        (None, _) => true,
    };
    one.then_some((n, tail))
}

/// True when `text` holds one of `list` that no zero count (`0 failed`) explains.
fn says(text: &str, list: &[&str]) -> bool {
    let w = words(text);
    w.iter().enumerate().any(|(i, (word, ..))| {
        let zero = i > 0 && matches!(w[i - 1].0.as_str(), "0" | "no" | "zero");
        list.contains(&word.as_str()) && !zero
    })
}

/// What one row says about `criterion`: evidence, a doubt, or nothing.
fn verdict(row: &Row, rest: &str, criterion: &str) -> Option<bool> {
    if row.unticked || says(rest, &DOUBT) || says(rest, &FAILED) {
        return Some(false);
    }
    // Left out: a reference the criterion holds itself, a bare "verified", an
    // English word of hex letters ("defaced") and a long count ("1000000 rows").
    let bare = |t: &str| {
        t.trim_matches(|c: char| !c.is_alphanumeric() && c != '#')
            .to_lowercase()
    };
    let own: Vec<String> = criterion.split_whitespace().map(bare).collect();
    let mut cited: Vec<String> = Vec::new();
    for t in rest.split_whitespace().map(bare) {
        let number = !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
        let named = cited
            .last()
            .is_some_and(|p| ["run", "id", "pr"].contains(&p.as_str()));
        let hex_word = t.len() >= 7 && t.bytes().all(|b| matches!(b, b'a'..=b'f'));
        let known = t.contains(|c: char| c.is_ascii_digit() || c == '/') && own.contains(&t);
        if !(known || hex_word || t.contains("verified") || (number && !named)) {
            cited.push(t);
        }
    }
    has_evidence(&cited.join(" ")).then_some(true)
}

/// The numbers (from 1) of the `criteria` that `comments`, oldest first, do not cover.
///
/// Why: "closed" is not "checked"; see the module doc for the rule.
/// What: see the module doc. A comment over [`MAX_TEXT`] covers nothing and
/// withdraws what came before, since it cannot be read whole.
/// Test: `full_evidence_clears_the_task`,
/// `closed_without_evidence_for_each_criterion_keeps_its_task`,
/// `evidence_from_an_outsider_an_old_comment_or_a_later_failure_does_not_count`.
pub(crate) fn uncovered(criteria: &[String], comments: &[&str]) -> Vec<usize> {
    let mut covered = vec![false; criteria.len()];
    for text in comments {
        if text.len() > MAX_TEXT {
            covered.fill(false);
            continue;
        }
        let mut spoke = false;
        for row in rows(text) {
            let labelled = label(&row.text);
            let numbered = row.number.filter(|_| row.in_section);
            for (i, criterion) in criteria.iter().enumerate() {
                let rest = match (labelled, without_criterion(&row.text, criterion)) {
                    (_, Some(rest)) => rest,
                    (Some((n, tail)), None) if n == i + 1 => tail.to_owned(),
                    (None, None) if numbered == Some(i + 1) => row.text.clone(),
                    _ => continue,
                };
                spoke = true;
                if let Some(v) = verdict(&row, &rest, criterion) {
                    covered[i] = v;
                }
            }
        }
        if !spoke && says(text, &FAILED) {
            covered.fill(false);
        }
    }
    let open = covered.iter().enumerate().filter(|(_, c)| !**c);
    open.map(|(i, _)| i + 1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn criteria_are_read_whole_or_refused() {
        let two = ["a works on x and y".to_owned(), "b works".to_owned()];
        for body in [
            "Acceptance criteria:\n- a works on x\n  - and y\n- [ ] b works\n",
            "## Acceptance criteria\n\n1. a works on x\nand y\n\n2. b works\n\n## Next\n- c",
            "**Acceptance criteria**\n* a works on x and y\n* b works\n\nRefs #1",
        ] {
            let got =
                criteria(body).map(|v| v.iter().map(|c| c.replace("- ", "")).collect::<Vec<_>>());
            assert_eq!(got.as_deref(), Ok(&two[..]), "{body}");
        }
        for body in [
            "Acceptance criteria: it works",
            "Acceptance criteria:\nit works",
            "```\n## Acceptance criteria\n- a\n```",
            "## Acceptance criteria\n- a\n## Acceptance criteria\n- b",
            "## Acceptance criteria\n- a\n\nMore:\n- b",
        ] {
            assert!(criteria(body).is_err(), "{body}");
        }
    }

    #[test]
    fn a_reference_inside_the_criterion_is_not_evidence() {
        let c = ["the rule of #12 holds".to_owned()];
        assert_eq!(uncovered(&c, &["- the rule of #12 holds"]), [1]);
        assert_eq!(uncovered(&c, &["AC1: the rule of #12"]), [1]);
        assert_eq!(uncovered(&c, &["AC1: verified"]), [1]);
        for loose in ["AC1: defaced", "AC1: 1000000 rows", "AC1: holds"] {
            assert_eq!(uncovered(&c, &[loose]), [1], "{loose}");
        }
        for text in [
            "- the rule of #12 holds: #13",
            "AC1: at 7180713a63",
            "AC1: run 991",
        ] {
            assert!(uncovered(&c, &[text]).is_empty(), "{text}");
        }
        // A word of the criterion does not break up the reference beside it.
        assert!(uncovered(&["a second run".to_owned()], &["AC1: run 991"]).is_empty());
    }

    #[test]
    fn the_latest_row_decides_and_ten_failed_is_not_zero_failed() {
        let c = ["a works".to_owned()];
        assert_eq!(uncovered(&c, &["AC1: #12", "AC1: failed, #13"]), [1]);
        assert!(uncovered(&c, &["AC1: failed, #12", "AC1: #13"]).is_empty());
        assert!(uncovered(&c, &["AC1: 9 passed; 0 failed, #12"]).is_empty());
        assert_eq!(uncovered(&c, &["AC1: 9 passed; 10 failed, #12"]), [1]);
        assert_eq!(uncovered(&c, &["AC1, AC2: #12"]), [1]);
        assert_eq!(uncovered(&c, &["AC12: #12"]), [1]);
        let long = "x".repeat(MAX_TEXT + 1);
        assert_eq!(uncovered(&c, &["AC1: #12", &long]), [1]);
    }
}
