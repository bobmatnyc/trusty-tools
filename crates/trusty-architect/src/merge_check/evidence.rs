//! Does a closed issue's closing evidence cover every acceptance criterion?
//!
//! Why: a verify task may clear only on proof for each criterion (#14154), and
//! issue text is untrusted. Both readers accept a fixed form and refuse all
//! else, so text nobody foresaw keeps the task. Nothing here runs the text or
//! passes it to a shell or a model.
//! What: [`criteria`] reads the one `Acceptance criteria` list of an issue
//! body; a line it does not know is an error. [`uncovered`] reads the closing
//! comments. A row names one criterion by `AC N`, by its whole text, or by a
//! `>` quote of it on the line before. What follows must be a word of [`PASS`]
//! and then references and [`LINK`] words, nothing more. From its first row to
//! its end a comment may hold only rows, table rules and the attribution
//! line. A comment that breaks this proves nothing. Text before the first row
//! is not read: it may tell of a failure, so earlier comments then no longer
//! count, and the comment's own rows must prove every criterion.
//! Test: `full_evidence_clears_the_task`,
//! `closed_without_evidence_for_each_criterion_keeps_its_task`,
//! `unreadable_criteria_keep_the_task_and_mark_it_for_a_person`,
//! `one_row_cannot_prove_two_criteria` (tests/merge_check.rs).

/// The longest issue body or comment that is read; a longer one is refused, not cut.
pub(crate) const MAX_TEXT: usize = 65_536;
/// The most criteria one issue may state (TICKETING.md allows four).
const MAX_CRITERIA: usize = 20;
/// Fewer words than this could be ordinary prose, so a person decides.
const MIN_WORDS: usize = 4;
/// The words that state a pass.
const PASS: [&str; 4] = ["pass", "passed", "met", "verified"];
/// The words that may stand between references.
const LINK: [&str; 10] = [
    "see", "pr", "run", "id", "ci", "commit", "job", "at", "in", "and",
];
/// The labels a line after the criteria list may start with.
const AFTER: [&str; 5] = [
    "related:",
    "refs:",
    "follow-up:",
    "follow-ups:",
    "\u{1f916}",
];
const SPLIT: &str = "the acceptance criteria list may not end where it seems to";

/// Tracks Markdown code fences over the lines of a text.
#[derive(Default)]
struct Fence(Option<(char, usize)>);

impl Fence {
    /// True when `line` opens, closes or is inside a fence.
    fn holds(&mut self, line: &str) -> bool {
        let c = line.chars().next().unwrap_or(' ');
        let n = line.chars().take_while(|x| *x == c).count();
        let rest = line.trim_start_matches(c);
        let mark = matches!(c, '`' | '~') && n >= 3;
        match self.0 {
            Some((open, len)) => {
                if mark && c == open && n >= len && rest.trim().is_empty() {
                    self.0 = None;
                }
                true
            }
            // "```x```" is a code span on one line.
            None if mark && !(c == '`' && rest.contains('`')) => {
                self.0 = Some((c, n));
                true
            }
            None => false,
        }
    }
}

/// A list item: its marker, its number when it has one, and its text.
fn marker(line: &str) -> Option<(char, Option<usize>, &str)> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let (number, rest) = line.split_at(digits);
    let kind = rest.chars().next()?;
    let known = match number {
        "" => "-*+".contains(kind),
        _ => ".)".contains(kind),
    };
    let text = rest.get(1..)?.strip_prefix(' ')?;
    known.then(|| (kind, number.parse().ok(), text.trim()))
}

/// `line` without its list marker and checkbox, and whether the box is unticked.
fn item(line: &str) -> (&str, bool) {
    let text = marker(line).map_or(line, |(_, _, t)| t);
    if let Some(t) = text.strip_prefix("[ ]") {
        return (t.trim(), true);
    }
    let ticked = ["[x]", "[X]"].iter().find_map(|t| text.strip_prefix(t));
    (ticked.unwrap_or(text).trim(), false)
}

/// The level of a `#` heading, 0 for any other line (`#12` is no heading).
fn heading(line: &str) -> usize {
    let n = line.bytes().take_while(|b| *b == b'#').count();
    let rest = &line[n..];
    let ok = (1..=6).contains(&n) && (rest.is_empty() || rest.starts_with([' ', '\t']));
    if ok { n } else { 0 }
}

/// The level of an `Acceptance criteria` heading; 0 for a bold or `:` label.
fn section(line: &str) -> Option<usize> {
    let bare = line.trim_matches(|c: char| "#*_: ".contains(c));
    let level = heading(line);
    let label = line.starts_with("**") || line.trim_end_matches(['*', '_']).ends_with(':');
    (bare.eq_ignore_ascii_case("acceptance criteria") && (level > 0 || label)).then_some(level)
}

/// True when `line` can only stand after the criteria list: a label of
/// [`AFTER`], `Refs #1, #2`, `Part of #1` or a rule. Other text may be a criterion.
///
/// Test: `only_a_label_line_ends_the_criteria_list`.
fn ends_list(line: &str) -> bool {
    let low = line.to_lowercase();
    let refs = ["refs ", "part of "]
        .iter()
        .find_map(|h| low.strip_prefix(h));
    let issue = |t: &str| {
        let n = t.trim_end_matches([',', '.']).strip_prefix('#');
        n.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    AFTER.iter().any(|a| low.starts_with(a))
        || refs.is_some_and(|r| r.split_whitespace().all(issue))
        || (line.len() >= 3 && line.bytes().all(|b| b == b'-'))
}

/// True when a line without a marker can only go on with the item above it.
fn wraps(line: &str) -> bool {
    let plain = |c: char| c.is_alphanumeric() || "`\"'([#*_".contains(c);
    let first = line.split_whitespace().next().unwrap_or("");
    let listed = first.len() <= 4 && first.ends_with(['.', ')']);
    let fence = line.starts_with("```");
    line.starts_with(plain) && !listed && !fence && label(line).is_none()
}

/// The acceptance criteria of an issue body, in order.
///
/// Why: a list read short would let an issue close on part of its criteria.
/// What: every line from the heading or label to the end of its section must
/// be known: an item of one flat list with one kind of marker, a wrapped line
/// of an item, a line of [`ends_list`], or a heading that ends the section. No
/// list, a second list, a fence, a table, a nested item, a gap in the numbers,
/// an item under [`MIN_WORDS`] words or two equal items is an error.
/// Test: `unreadable_criteria_keep_the_task_and_mark_it_for_a_person`,
/// `a_criterion_line_that_starts_with_an_issue_number_is_read_whole`,
/// `a_criterion_too_short_to_match_goes_to_a_person`.
pub(crate) fn criteria(body: &str) -> Result<Vec<String>, &'static str> {
    if body.len() > MAX_TEXT {
        return Err("the issue body is too long to read");
    }
    let named = body.to_lowercase().matches("acceptance criteri").count();
    if named != 1 || body.contains("<!--") {
        return Err("no single acceptance criteria list");
    }
    let mut lines = body.lines();
    let mut fence = Fence::default();
    let level = lines
        .by_ref()
        .filter(|l| !fence.holds(l.trim()))
        .find_map(|l| section(l.trim()))
        .ok_or("no single acceptance criteria list")?;
    let mut out: Vec<String> = Vec::new();
    let mut form = None;
    let (mut gap, mut ended) = (false, false);
    for raw in lines {
        let line = raw.trim();
        let indent = raw.len() - raw.trim_start().len();
        if line.is_empty() {
            gap = true;
            continue;
        }
        match heading(line) {
            0 => {}
            h if h <= level => break,
            _ => return Err(SPLIT),
        }
        if gap && !out.is_empty() && ends_list(line) {
            ended = true;
        } else if let Some((kind, number, _)) = marker(line) {
            let same = *form.get_or_insert((kind, indent)) == (kind, indent);
            let (text, _) = item(line);
            let n = out.len() + 1;
            let counted = number.is_none_or(|x| x == n) && label(text).is_none_or(|l| l.0 == n);
            if ended || !same || !counted {
                return Err(SPLIT);
            }
            out.push(text.to_owned());
        } else {
            let Some(last) = out.last_mut().filter(|_| !ended) else {
                return Err(SPLIT);
            };
            if (gap && indent < 2) || !wraps(line) {
                return Err(SPLIT);
            }
            last.push(' ');
            last.push_str(line);
        }
        gap = false;
    }
    let read: Vec<Vec<String>> = out.iter().map(|c| plain_words(c)).collect();
    if out.is_empty() || out.len() > MAX_CRITERIA {
        return Err("no acceptance criteria list of a usable length");
    }
    if read.iter().any(|w| w.len() < MIN_WORDS) {
        return Err("an acceptance criterion is too short to match");
    }
    if (1..read.len()).any(|i| read[..i].contains(&read[i])) {
        return Err("two acceptance criteria read the same");
    }
    Ok(out)
}

/// The alphanumeric words of `s`, lower case, each with the byte after it.
fn words(s: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices().chain([(s.len(), ' ')]) {
        match (c.is_alphanumeric(), start) {
            (true, None) => start = Some(i),
            (false, Some(a)) => {
                out.push((s[a..i].to_lowercase(), i));
                start = None;
            }
            _ => {}
        }
    }
    out
}

fn plain_words(s: &str) -> Vec<String> {
    words(s).into_iter().map(|(w, _)| w).collect()
}

/// What follows `criterion` in `text`, when `text` starts with all its words.
fn after<'a>(text: &'a str, criterion: &str) -> Option<&'a str> {
    let (have, want) = (words(text), plain_words(criterion));
    let head = have.get(..want.len())?;
    let same = head.iter().map(|(w, _)| w).eq(want.iter());
    same.then(|| head.last().map_or(text, |(_, end)| &text[*end..]))
}

/// The number a row starts with, and what follows: `AC2: ..`, `Criterion 2 ..`.
/// `AC1-2`, `AC1/2` and `AC1, AC2` name more than one criterion, so none.
fn label(text: &str) -> Option<(usize, &str)> {
    let t = text.trim_start_matches(['*', '_', ' ']);
    let low = t.to_ascii_lowercase();
    let head = ["acceptance criterion", "criterion", "ac"]
        .iter()
        .find(|h| low.starts_with(**h))?
        .len();
    let rest = t[head..].trim_start_matches([' ', '-', '#']);
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let (n, tail) = rest.split_at(digits);
    let mut next = tail.chars();
    let one = match (next.next(), next.next()) {
        (Some('-'), Some(c)) => !c.is_ascii_digit(),
        (Some('/' | ',' | '&'), _) => false,
        (Some(c), _) => !c.is_alphanumeric(),
        (None, _) => true,
    };
    n.parse().ok().filter(|_| one).map(|n| (n, tail))
}

/// True when `text` states a pass and cites a reference, and says nothing else.
///
/// Why: a list of words that spoil a proof is never complete, so this names
/// the words that make one.
/// What: the first word is one of [`PASS`]. Each other one is a [`LINK`] word
/// or a reference: `#12`, `PR 12`, `run 991`, a commit or an `https` URL. At
/// least one reference is not in `criterion`, which would prove nothing.
/// Test: `closed_without_evidence_for_each_criterion_keeps_its_task`,
/// `only_a_pass_with_a_reference_is_proof`.
fn proof(text: &str, criterion: &str) -> bool {
    let tokens = |s: &str| -> Vec<String> {
        s.split(|c: char| c.is_whitespace() || "|,;()[]".contains(c))
            .map(|t| t.trim_matches(|c: char| "*_`.:-\u{2013}\u{2014}".contains(c)))
            .filter(|t| !t.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (said, own) = (tokens(text), tokens(criterion));
    let Some((first, rest)) = said.split_first() else {
        return false;
    };
    let (mut cited, mut before) = (false, first.as_str());
    for t in rest {
        let named = ["pr", "run", "id", "job"].contains(&before) && digits(t);
        let hex = (7..=40).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_hexdigit());
        let commit = hex && !digits(t) && t.contains(|c: char| c.is_ascii_digit());
        let url = t.strip_prefix("https://").is_some_and(|u| u.contains('.'));
        if named || commit || url || t.strip_prefix('#').is_some_and(digits) {
            cited = cited || !own.contains(t);
        } else if !LINK.contains(&t.as_str()) {
            return false;
        }
        before = t;
    }
    cited && PASS.contains(&first.as_str())
}

/// The criterion a row names, by index, and whether the row proves it. A row
/// that fits more than one criterion proves none of them.
fn row(line: &str, criteria: &[String]) -> Vec<(usize, bool)> {
    let line = line.trim_start_matches(['|', ' ']);
    let (text, unticked) = item(line);
    if let Some((n, tail)) = label(text) {
        let Some(criterion) = n.checked_sub(1).and_then(|i| criteria.get(i)) else {
            return Vec::new();
        };
        let rest = after(tail, criterion).unwrap_or(tail);
        return vec![(n - 1, !unticked && proof(rest, criterion))];
    }
    let fits: Vec<(usize, &str)> = criteria
        .iter()
        .enumerate()
        .filter_map(|(i, c)| after(text, c).map(|rest| (i, rest)))
        .collect();
    let one = fits.len() == 1 && !unticked;
    fits.into_iter()
        .map(|(i, rest)| (i, one && proof(rest, &criteria[i])))
        .collect()
}

/// What one comment says.
struct Said {
    /// Its verdict on each criterion it names.
    rows: Vec<Option<bool>>,
    /// It holds text before its first row, which nothing read.
    unread: bool,
}

/// What one comment says of each criterion; `None` when it proves nothing.
fn verdicts(text: &str, criteria: &[String]) -> Option<Said> {
    if text.len() > MAX_TEXT || text.contains("<!--") {
        return None;
    }
    let mut said: Vec<Option<bool>> = vec![None; criteria.len()];
    // A second row for a criterion makes both worthless.
    let mut say = |i: usize, v: bool| said[i] = Some(v && said[i].is_none());
    let mut fence = Fence::default();
    let (mut started, mut unread, mut quoted) = (false, false, None);
    for raw in text.lines() {
        let line = raw.trim();
        let code = fence.holds(line) || raw.starts_with("    ") || raw.starts_with('\t');
        if line.is_empty() && !code {
            continue;
        }
        if code {
            if started {
                return None;
            }
            unread = true;
            continue;
        }
        if let Some(q) = line.strip_prefix('>') {
            let q = plain_words(item(q.trim()).0);
            if let Some(i) = quoted.take() {
                say(i, false);
            }
            quoted = criteria.iter().position(|c| plain_words(c) == q);
            if quoted.is_none() && started {
                return None;
            }
            started = started || quoted.is_some();
            unread = unread || !started;
            continue;
        }
        if let Some(i) = quoted.take() {
            say(i, proof(line, &criteria[i]));
            continue;
        }
        let found = row(line, criteria);
        let rule = line.contains("--") && line.chars().all(|c| "|-: ".contains(c));
        if found.is_empty() && !rule && !line.starts_with('\u{1f916}') {
            if started {
                return None;
            }
            unread = true;
        }
        started = started || !found.is_empty();
        found.into_iter().for_each(|(i, v)| say(i, v));
    }
    if let Some(i) = quoted {
        say(i, false);
    }
    started.then_some(Said { rows: said, unread })
}

/// The numbers (from 1) of the `criteria` that `comments`, oldest first, do not prove.
///
/// Why: "closed" is not "checked"; see the module doc for the rule.
/// What: the latest row of a criterion decides. A comment with any text that is
/// not a row withdraws what came before it: it may say that the check is void.
/// Test: `full_evidence_clears_the_task`,
/// `evidence_from_an_outsider_an_old_comment_or_a_later_failure_does_not_count`,
/// `a_later_comment_with_unread_text_withdraws_earlier_passes`.
pub(crate) fn uncovered(criteria: &[String], comments: &[&str]) -> Vec<usize> {
    let mut covered = vec![false; criteria.len()];
    for text in comments {
        let said = verdicts(text, criteria);
        if said.as_ref().is_none_or(|s| s.unread) {
            covered.fill(false);
        }
        if let Some(said) = said {
            let new = covered.iter_mut().zip(said.rows);
            new.for_each(|(c, v)| *c = v.unwrap_or(*c));
        }
    }
    let open = covered.iter().enumerate().filter(|(_, c)| !**c);
    open.map(|(i, _)| i + 1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn criteria_are_read_whole() {
        for body in [
            "Acceptance criteria:\n- a works on x and y\n- [ ] b works on x and y\n",
            "## Acceptance criteria\n\n1. a works on x\nand y\n\n2. b works on x and\n   y\n\n# N\n- c",
            "**Acceptance criteria**\n* a works on x\n\n  and y\n* b works on x and y\n\nRefs #1",
            "```x```\n### Acceptance criteria:\n- a works on x and y\n- b works on x and y\n### Next\nx",
        ] {
            let got = criteria(body);
            let want = ["a works on x and y", "b works on x and y"].map(str::to_owned);
            assert_eq!(got.as_deref(), Ok(&want[..]), "{body}");
        }
        let many = "- a works on x and y\n".repeat(MAX_CRITERIA + 1);
        assert!(criteria(&format!("## Acceptance criteria\n{many}")).is_err());
        assert!(criteria("```\n## Acceptance criteria\n- a works on x\n```").is_err());
    }

    #[test]
    fn only_a_pass_with_a_reference_is_proof() {
        let c = "the rule of #12 and PR 5 holds";
        for yes in [
            ": pass, #13",
            " | **Pass** | [CI](https://example.com/1) |",
            " - passed (PR 13, commit 7180713a63).",
            ": met: run 991 and #12",
            " verified in job 5",
        ] {
            let own = proof(yes, c);
            assert_eq!(own, !yes.contains("job 5"), "{yes}");
            assert!(proof(yes, "other"), "{yes}");
        }
        for no in [
            "",
            ": #13",
            ": pass",
            ": pass, #12",
            ": pass, PR 5",
            ": pass? #13",
            ": pass/fail #13",
            ": ~~pass~~ #13",
            ": passing, #13",
            ": pass, #13 later",
            ": pass, 1234567",
            ": pass, #x",
            ": pass, defaced",
            ": pass, http://example.com",
            ": un-pass #13",
            ": no pass #13",
        ] {
            assert!(!proof(no, c), "{no}");
        }
    }

    #[test]
    fn a_row_that_fits_two_criteria_proves_neither() {
        let c = ["a works on x".to_owned(), "a works on x: pass".to_owned()];
        assert_eq!(
            row("- a works on x: pass, #12", &c),
            [(0, false), (1, false)]
        );
        assert_eq!(row("- a works on x: pass, #12", &c[..1]), [(0, true)]);
    }

    #[test]
    fn the_latest_comment_decides() {
        let c = ["a works on x".to_owned()];
        assert_eq!(uncovered(&c, &["AC1: pass, #12", "AC1: failed, #13"]), [1]);
        assert!(uncovered(&c, &["AC1: failed, #12", "AC1: pass, #13"]).is_empty());
        assert_eq!(uncovered(&c, &["AC12: pass, #12"]), [1]);
        assert_eq!(uncovered(&c, &["AC0: pass, #12"]), [1]);
        let long = "x".repeat(MAX_TEXT + 1);
        for void in [
            &long,
            "Thanks.",
            "<!-- AC1: pass, #12",
            "    AC1: pass, #12",
        ] {
            assert_eq!(uncovered(&c, &["AC1: pass, #12", void]), [1], "{void:.20}");
        }
    }
}
