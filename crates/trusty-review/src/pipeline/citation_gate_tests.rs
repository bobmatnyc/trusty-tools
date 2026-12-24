//! Unit tests for the line-citation gate (#8905).

use super::*;
use crate::models::{Effort, Finding, Verdict};
use crate::pipeline::diff_analyzer::models::{
    DroppedFile, FileDisposition, FilteredDiff, FilteredFile, FilteredHunk,
};
use std::collections::HashMap;

// ─── Fixtures ────────────────────────────────────────────────────────────────

/// The line of `src/billing.rs` that holds the summing code.
const SUM_LINE: u32 = 30;

/// The body every "correct" finding carries: a quote of [`SUM_LINE`].
const SUM_QUOTE: &str = "`amounts.iter().sum::<u64>()` can overflow on large invoices.";

fn hunk(header: &str, lines: Vec<String>) -> FilteredHunk {
    FilteredHunk {
        header: header.to_string(),
        lines,
        substantive_confidence: 1.0,
        reason_kept: "test".to_string(),
    }
}

fn lines(raw: &[&str]) -> Vec<String> {
    raw.iter().map(|l| l.to_string()).collect()
}

fn file(name: &str, disposition: FileDisposition, hunks: Vec<FilteredHunk>) -> FilteredFile {
    FilteredFile {
        filename: name.to_string(),
        status: "added".to_string(),
        disposition,
        hunks,
        dropped_hunks: Vec::new(),
        summary_line: Some("summary".to_string()),
    }
}

fn diff(files: Vec<FilteredFile>) -> FilteredDiff {
    FilteredDiff {
        files,
        dropped_files: Vec::new(),
        drop_hunk_counts: HashMap::new(),
        original_byte_size: 0,
        filtered_byte_size: 0,
    }
}

/// `src/billing.rs`: a new 40-line file; line [`SUM_LINE`] sums the amounts.
fn billing_lines() -> Vec<String> {
    (1..=40)
        .map(|i| {
            if i == SUM_LINE {
                "+    let total = amounts.iter().sum::<u64>();".to_string()
            } else {
                format!("+    let value_{i} = step_{i}(input);")
            }
        })
        .collect()
}

fn billing_file() -> FilteredFile {
    file(
        "src/billing.rs",
        FileDisposition::Kept,
        vec![hunk("@@ -0,0 +1,40 @@", billing_lines())],
    )
}

fn billing_index() -> LineIndex {
    LineIndex::from_filtered(&diff(vec![billing_file()]))
}

/// `src/billing.rs` plus a one-line `src/other.rs` holding `other_line`.
fn two_file_index(other_line: &str) -> LineIndex {
    let other = file(
        "src/other.rs",
        FileDisposition::Kept,
        vec![hunk("@@ -0,0 +1,1 @@", lines(&[other_line]))],
    );
    LineIndex::from_filtered(&diff(vec![billing_file(), other]))
}

fn finding(file: &str, line: Option<u32>, body: &str) -> Finding {
    let mut f = Finding::new(file, "overflow", body, "use checked_add", 0.9, Effort::High);
    f.line = line;
    f
}

/// Run the gate and return `(dropped, reanchored)`.
fn gate(findings: &mut Vec<Finding>, index: &LineIndex) -> (usize, usize) {
    let report = enforce_line_citations(findings, index);
    (report.dropped, report.reanchored)
}

fn gate_one(file: &str, line: Option<u32>, body: &str, index: &LineIndex) -> Vec<Finding> {
    let mut findings = vec![finding(file, line, body)];
    gate(&mut findings, index);
    findings
}

// ─── #8905 fail-first cases (a)–(d) ────────────────────────────────────────────

#[test]
fn a_finding_cited_twelve_lines_off_is_reanchored() {
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE - 12), SUM_QUOTE)];
    assert_eq!(gate(&mut findings, &billing_index()), (0, 1));
    assert_eq!(findings[0].line, Some(SUM_LINE));
    assert_eq!(
        findings[0].citation_correction,
        Some(CitationCorrection {
            from_line: Some(SUM_LINE - 12),
            to_line: SUM_LINE,
            removed_code: false,
        })
    );
}

#[test]
fn a_finding_whose_quoted_code_is_absent_is_dropped() {
    let body = "`flush_all()` is never awaited, so the ledger write is lost.";
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE), body)];
    assert_eq!(gate(&mut findings, &billing_index()), (1, 0));
}

#[test]
fn a_finding_cited_beyond_eof_is_dropped() {
    // The quote IS in the file, so only the #4999/#5023 line check can drop it.
    let mut findings = vec![finding("src/billing.rs", Some(90), SUM_QUOTE)];
    assert_eq!(gate(&mut findings, &billing_index()), (1, 0));
}

#[test]
fn a_finding_with_no_anchor_is_dropped() {
    let body = "This total can overflow on large invoices.";
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE), body)];
    assert_eq!(gate(&mut findings, &billing_index()), (1, 0));
}

// ─── Critic round (#8905 rows 1–3, 6, 7) ───────────────────────────────────────

/// #9188 B (inverts #8949 ruling (a)): a finding with one quote that is not
/// in the file is withheld, never kept as `citation_partial`.
#[test]
fn a_finding_with_one_real_and_one_illustrative_snippet_is_withheld() {
    let body = "`amounts.iter().sum::<u64>()` then `ledger.flush_all()` loses the total.";
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE), body)];
    let report = enforce_line_citations(&mut findings, &billing_index());
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(report.dropped, 1);
    assert_eq!(
        report.withheld_findings[0].missing_fragment.as_deref(),
        Some("ledger.flush_all()")
    );
}

/// Deprecated `GateReport::partial` keeps its #8949 meaning, the number of
/// kept findings marked `citation_partial`: a partly quoted finding is
/// withheld now (#9188 B), so it does not count; a kept finding that already
/// carries the mark does.
#[test]
#[allow(deprecated)]
fn gate_report_partial_counts_only_kept_partial_findings() {
    let partly_quoted = "`amounts.iter().sum::<u64>()` then `ledger.flush_all()` loses the total.";
    let mut marked = finding("src/billing.rs", Some(SUM_LINE), SUM_QUOTE);
    marked.citation_partial = true;
    let mut findings = vec![
        finding("src/billing.rs", Some(SUM_LINE), partly_quoted),
        marked,
    ];
    let report = enforce_line_citations(&mut findings, &billing_index());
    assert_eq!(report.dropped, 1, "the partly quoted finding is withheld");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(report.partial, 1, "only the kept, marked finding counts");
}

/// #8949 fix 1: a drop names the fragment that failed and keeps the finding.
#[test]
fn a_dropped_finding_names_its_missing_snippet() {
    let body = "`ledger.flush_all()` is never awaited, so the total is lost.";
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE), body)];
    let report = enforce_line_citations(&mut findings, &billing_index());
    assert!(findings.is_empty());
    let withheld = &report.withheld_findings[0];
    assert_eq!(
        withheld.missing_fragment.as_deref(),
        Some("ledger.flush_all()")
    );
    assert_eq!(withheld.reason, SNIPPET_ABSENT);
    assert_eq!(withheld.finding.description, body);
}

/// #8949 fix 3: a double-quoted English phrase is not required code.
#[test]
fn a_double_quoted_prose_phrase_is_not_a_required_snippet() {
    for body in [
        "`amounts.iter().sum::<u64>()` can overflow, so the invoice is \"silently truncated\".",
        "`let total = amounts.iter().sum::<u64>();` never logs \"total overflowed\" here.",
    ] {
        let kept = gate_one("src/billing.rs", Some(SUM_LINE), body, &billing_index());
        assert_eq!(kept.len(), 1, "{body}");
        assert!(!kept[0].citation_partial, "{body}: {:?}", kept[0]);
    }
}

/// Error arm (#8949): a partial finding whose present quote is ambiguous off
/// the cited line still drops, naming the missing fragment.
#[test]
fn a_partial_finding_that_cannot_be_placed_is_dropped() {
    let body = "`(input)` is unchecked before `ledger.flush_all()`.";
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE), body)];
    let report = enforce_line_citations(&mut findings, &billing_index());
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(
        report.withheld_findings[0].missing_fragment.as_deref(),
        Some("ledger.flush_all()")
    );
}

/// Row 1: the critic's input — a quote absent from the file, whose words are
/// on the cited line, does not verify.
#[test]
fn a_fabricated_quote_does_not_verify_through_its_own_identifiers() {
    let body = "`amounts.iter().sum::<u64>().unwrap()` panics on overflow.";
    let kept = gate_one("src/billing.rs", Some(SUM_LINE), body, &billing_index());
    assert!(kept.is_empty(), "{kept:?}");
}

/// Row 2. Fail-open mutation: `Run::new(false, …)` in `flush_removed`.
#[test]
fn an_old_side_line_number_never_satisfies_a_citation() {
    let index = LineIndex::from_filtered(&diff(vec![file(
        "src/load.rs",
        FileDisposition::Kept,
        vec![hunk(
            "@@ -100,3 +150,3 @@",
            lines(&[
                " fn load(x: &str) -> u32 {",
                "-  let n = parse(x).unwrap();",
                "+  let n = parse(x)?;",
                "   n",
            ]),
        )],
    )]));
    let kept = gate_one(
        "src/load.rs",
        Some(101),
        "The removed `parse(x).unwrap()` panicked.",
        &index,
    );
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].line, Some(151));
    assert!(kept[0].citation_correction.is_some_and(|c| c.removed_code));
}

/// #9188 F: a quote found only on removed (base-only) lines does not verify a
/// finding about the head code, even at the deletion's own position.
#[test]
fn a_base_only_quote_does_not_verify_a_finding_about_head_code() {
    let index = LineIndex::from_filtered(&diff(vec![file(
        "src/load.rs",
        FileDisposition::Kept,
        vec![hunk(
            "@@ -100,3 +150,3 @@",
            lines(&[
                " fn load(x: &str) -> u32 {",
                "-  let n = parse(x).unwrap();",
                "+  let n = parse(x)?;",
                "   n",
            ]),
        )],
    )]));
    let kept = gate_one(
        "src/load.rs",
        Some(151),
        "`parse(x).unwrap()` panics on bad input.",
        &index,
    );
    assert!(kept.is_empty(), "{kept:?}");
}

/// #9188 I: an anchor must fall on the cited lines. A prose quote on the
/// cited line no longer holds a finding whose quoted code is elsewhere, and a
/// range must contain the whole quoted span.
#[test]
fn an_anchor_must_fall_on_the_cited_lines() {
    let body = "`amounts.iter().sum::<u64>()` overflows, unlike \"let value_12 = step_12(input)\".";
    let kept = gate_one("src/billing.rs", Some(12), body, &billing_index());
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].line, Some(SUM_LINE), "{:?}", kept[0]);

    let body = "Overflow [code: `src/billing.rs:31-32` — \"sum::<u64>(); let value_31\"].";
    let kept = gate_one("src/billing.rs", Some(31), body, &billing_index());
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(
        kept[0].description.contains("`src/billing.rs:30-31`"),
        "{}",
        kept[0].description
    );
}

/// #9188 D: a `[gh: …]` citation the fetched context does not hold is
/// withheld; the gate no longer strips it and fails open.
#[test]
fn a_gh_citation_absent_from_the_context_is_withheld() {
    let body = format!("{SUM_QUOTE} [gh: #99999 — \"fix the overflow race in billing\"]");
    let mut result = blocking_result(vec![finding("src/billing.rs", Some(SUM_LINE), &body)]);
    gate_posted_findings(&mut result, &diff(vec![billing_file()]));
    assert!(result.findings.is_empty(), "{:?}", result.findings);
    assert_eq!(result.withheld_findings.len(), 1);
}

/// Gate one [`SUM_LINE`] finding with `body` over the billing file, with
/// `refs` as the fetched context; returns how many findings survive.
fn kept_with_refs(body: &str, refs: &str) -> usize {
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE), body)];
    enforce_line_citations(&mut findings, &billing_index().with_refs(refs));
    findings.len()
}

/// #9188 D hole (a): with an excerpt present, the reference id is checked
/// too, so a bogus issue number does not resolve through a real excerpt.
#[test]
fn a_gh_citation_with_a_bogus_id_and_a_real_excerpt_is_withheld() {
    let refs = "Follows #42: overflow fixed by checked_add in billing.";
    let body = format!("{SUM_QUOTE} [gh: #99999 — \"overflow fixed by checked_add\"]");
    assert_eq!(kept_with_refs(&body, refs), 0);
    let body = format!("{SUM_QUOTE} [gh: #42 — \"overflow fixed by checked_add\"]");
    assert_eq!(kept_with_refs(&body, refs), 1, "control");
}

/// #9188 D hole (b): an id matches only as a whole token, never inside a
/// longer reference.
#[test]
fn a_gh_citation_id_matches_only_as_a_whole_token() {
    let refs = "Tracked in #9188 and PROJ-12; mirrored at bobmatnyc/trusty-tools#77.";
    for (cite, kept) in [
        ("[gh: #918]", 0),
        ("[jira: PROJ-1]", 0),
        ("[jira: ROJ-12]", 0),
        ("[gh: #9188]", 1),
        ("[jira: PROJ-12]", 1),
        ("[gh: #77]", 1),
    ] {
        let body = format!("{SUM_QUOTE} {cite}");
        assert_eq!(kept_with_refs(&body, refs), kept, "{cite}");
    }
}

/// #9188 D: a context excerpt shorter than the code-quote floor
/// (`MIN_SPAN_LEN`) matches almost any context, so it verifies nothing.
#[test]
fn a_short_context_excerpt_does_not_verify_a_citation() {
    let refs = "Follows #42: overflow fixed by checked_add in billing.";
    let body = format!("{SUM_QUOTE} [gh: #42 — \"overflow\"]");
    assert_eq!(kept_with_refs(&body, refs), 0);
}

#[test]
fn a_removed_line_counts_only_at_its_new_side_position() {
    let index = LineIndex::from_filtered(&diff(vec![file(
        "src/a.rs",
        FileDisposition::Kept,
        vec![hunk(
            "@@ -10,3 +10,2 @@",
            lines(&[" fn run() {", "-    guard.check()?;", "     work();"]),
        )],
    )]));
    let mut findings = vec![finding(
        "src/a.rs",
        Some(11),
        "Removing `guard.check()?` drops auth.",
    )];
    // #9188 F: cited at its deletion's position, the removal finding holds as
    // it stands — no correction, so the post-verifier re-check accepts it.
    assert_eq!(gate(&mut findings, &index), (0, 0));
    assert_eq!(findings[0].citation_correction, None);
    assert_eq!(resolves_at_head(&findings[0], &index), Ok(()));
}

/// #9188 F with L: a removal finding the gate moved to its deletion's
/// position resolves there afterwards, so the re-check keeps it.
#[test]
fn a_moved_removal_finding_resolves_at_the_head() {
    let index = LineIndex::from_filtered(&diff(vec![file(
        "src/a.rs",
        FileDisposition::Kept,
        vec![hunk(
            "@@ -10,3 +10,2 @@",
            lines(&[" fn run() {", "-    guard.check()?;", "     work();"]),
        )],
    )]));
    let mut findings = vec![finding(
        "src/a.rs",
        Some(10),
        "Removing `guard.check()?` drops auth.",
    )];
    assert_eq!(gate(&mut findings, &index), (0, 1));
    assert_eq!(findings[0].line, Some(11));
    assert_eq!(resolves_at_head(&findings[0], &index), Ok(()));
}

/// Row 3: `b'e'` inside a double-quoted excerpt is not a snippet of its own.
#[test]
fn a_char_literal_in_an_excerpt_is_not_a_snippet() {
    let body = "Bad match [code: `src/billing.rs:17` — \"if b == b'e'\"] here.";
    let kept = gate_one("src/billing.rs", Some(17), body, &billing_index());
    assert!(kept.is_empty(), "{kept:?}");
}

/// Row 3: `?;` and `Ok(())` match almost anywhere, so they anchor nothing.
#[test]
fn a_generic_snippet_does_not_anchor() {
    let index = LineIndex::from_filtered(&diff(vec![file(
        "src/io.rs",
        FileDisposition::Kept,
        vec![hunk(
            "@@ -0,0 +1,3 @@",
            lines(&["+    read(a)?;", "+    write(b)?;", "+    Ok(())"]),
        )],
    )]));
    for body in ["`?;` swallows the error.", "`Ok(())` hides the failure."] {
        let kept = gate_one("src/io.rs", Some(1), body, &index);
        assert!(kept.is_empty(), "{body}: {kept:?}");
    }
}

/// Row 3. Fail-open mutation: `o.len() >= 1` for `o.len() == 1` in the
/// re-anchor arm of `check_citation`.
#[test]
fn an_ambiguous_anchor_off_the_cited_line_is_dropped() {
    let kept = gate_one(
        "src/billing.rs",
        Some(SUM_LINE),
        "`(input)` is unchecked.",
        &billing_index(),
    );
    assert!(kept.is_empty(), "{kept:?}");
}

/// Row 6: a lineless `[code: …]` locator is checked in its own file.
#[test]
fn a_lineless_bracket_is_checked_in_its_own_file() {
    let body = format!("{SUM_QUOTE} [code: `src/other.rs` — \"never_called_helper()\"]");
    let kept = gate_one(
        "src/billing.rs",
        Some(SUM_LINE),
        &body,
        &two_file_index("+fn other_helper() {}"),
    );
    assert!(kept.is_empty(), "{kept:?}");
}

/// Row 6: an excerpt for `src/other.rs` does not anchor `src/billing.rs`.
#[test]
fn a_bracket_excerpt_anchors_only_its_own_file() {
    let body = "Overflow [code: `src/other.rs:1` — \"amounts.iter().sum::<u64>()\"]";
    let index = two_file_index("+let total = amounts.iter().sum::<u64>();");
    let kept = gate_one("src/billing.rs", Some(18), body, &index);
    assert!(kept.is_empty(), "{kept:?}");
}

/// Row 7: a padded locator is rewritten by byte range.
#[test]
fn a_padded_locator_is_rewritten_in_place() {
    let body =
        format!("{SUM_QUOTE} [code: ` src/billing.rs:18 ` — \"let total = amounts.iter()\"]");
    let kept = gate_one("src/billing.rs", Some(SUM_LINE), &body, &billing_index());
    assert_eq!(kept.len(), 1);
    assert!(
        kept[0].description.contains("`src/billing.rs:30`") && !kept[0].description.contains(":18"),
        "{}",
        kept[0].description
    );
}

// ─── Fail closed (#8905 item 4) ────────────────────────────────────────────────

/// Fail-open mutation this pins: `Err(_) => None` in the error arm of
/// `enforce_line_citations`.
#[test]
fn a_file_with_a_malformed_hunk_header_fails_closed() {
    let index = LineIndex::from_filtered(&diff(vec![file(
        "src/billing.rs",
        FileDisposition::Kept,
        vec![hunk("@@ not a header @@", billing_lines())],
    )]));
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE), SUM_QUOTE)];
    assert_eq!(gate(&mut findings, &index), (1, 0));
}

#[test]
fn a_summary_only_file_fails_closed() {
    let mut filtered = diff(vec![file(
        "src/big.rs",
        FileDisposition::SummaryOnly,
        vec![],
    )]);
    filtered.dropped_files.push(DroppedFile {
        path: "Cargo.lock".to_string(),
        reason: "lockfile".to_string(),
    });
    let index = LineIndex::from_filtered(&filtered);
    let mut findings = vec![
        finding("src/big.rs", Some(3), "`parse_config(raw)` ignores errors."),
        finding("Cargo.lock", Some(3), "`serde_json` is pinned twice."),
        finding(
            "src/absent.rs",
            Some(3),
            "`parse_config(raw)` ignores errors.",
        ),
    ];
    assert_eq!(gate(&mut findings, &index), (3, 0));
}

#[test]
fn a_finding_citing_no_file_is_dropped() {
    let mut findings = vec![finding(UNKNOWN_FILE_PLACEHOLDER, None, SUM_QUOTE)];
    assert_eq!(gate(&mut findings, &billing_index()), (1, 0));
}

// ─── Kept and re-anchored shapes ───────────────────────────────────────────────

#[test]
fn a_finding_whose_line_holds_its_code_is_kept_unchanged() {
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE), SUM_QUOTE)];
    assert_eq!(gate(&mut findings, &billing_index()), (0, 0));
    assert_eq!(findings[0].citation_correction, None);
}

/// #9188 E (inverts the #8905 identifier fallback): a finding that quotes no
/// code is withheld, even when an identifier in its prose is in the file.
#[test]
fn a_prose_identifier_no_longer_anchors_a_finding() {
    let body = "The call to step_12 discards its error.";
    let kept = gate_one("src/billing.rs", Some(3), body, &billing_index());
    assert!(kept.is_empty(), "{kept:?}");
}

/// #9188 E (Architect ruling, inverts the backtick-identifier anchor): a
/// bare backtick identifier with no other quote names code without quoting
/// it, so it anchors nothing, even on its own line.
#[test]
fn a_backtick_identifier_alone_does_not_anchor_a_finding() {
    for (body, line) in [
        ("The call to `step_12` discards its error.", 12),
        ("The call to `step_12` discards its error.", 3),
        ("`step_12()` discards its error.", 12),
    ] {
        let kept = gate_one("src/billing.rs", Some(line), body, &billing_index());
        assert!(kept.is_empty(), "{body} at {line}: {kept:?}");
    }
    let body = "`step_12(input)` discards its error.";
    let kept = gate_one("src/billing.rs", Some(12), body, &billing_index());
    assert_eq!(kept.len(), 1, "control: a quoted call is code");
}

#[test]
fn a_finding_with_no_line_is_anchored_to_its_code() {
    let kept = gate_one(
        "src/billing.rs",
        None,
        "`sum::<u64>()` can overflow.",
        &billing_index(),
    );
    assert_eq!(kept[0].line, Some(SUM_LINE));
}

#[test]
fn a_bracket_citation_is_rewritten_to_the_verified_line() {
    let body = "Overflow [code: `src/billing.rs:18` — \"let total = amounts.iter()\"] here.";
    let kept = gate_one("src/billing.rs", Some(SUM_LINE), body, &billing_index());
    assert!(
        kept[0].description.contains("`src/billing.rs:30`"),
        "{}",
        kept[0].description
    );
}

#[test]
fn the_gate_is_idempotent() {
    let mut findings = vec![finding("src/billing.rs", Some(SUM_LINE - 12), SUM_QUOTE)];
    let index = billing_index();
    gate(&mut findings, &index);
    assert_eq!(gate(&mut findings, &index), (0, 0));
    assert_eq!(findings[0].line, Some(SUM_LINE));
}

#[test]
fn parse_locator_reads_lines_and_ranges() {
    let parsed = |l: &str| parse_locator(l).ok();
    assert_eq!(
        parsed("a.rs:12"),
        Some(("a.rs".to_string(), Some((12, 12))))
    );
    assert_eq!(
        parsed("a.rs:L3-L5"),
        Some(("a.rs".to_string(), Some((3, 5))))
    );
    assert_eq!(
        parsed("docs/spec.md"),
        Some(("docs/spec.md".to_string(), None))
    );
    assert!(matches!(
        parse_locator("a.rs:12-x"),
        Err(GateError::BadLocator(_))
    ));
}

/// #9188: the two locator parsers agree on every form both accept.
#[test]
fn locator_span_agrees_with_parse_locator() {
    use crate::pipeline::citation_check::locator_span;
    for locator in [
        "a.rs:12",
        "a.rs:10-20",
        "a.rs:L10",
        "a.rs:L10-L20",
        "a.rs:20-10",
        "src/x/a.rs: 7",
        "a.rs",
        "docs/foo.md:section",
        r"C:\x.rs:5",
    ] {
        let gate = parse_locator(locator).expect("both parsers accept this form");
        assert_eq!(locator_span(locator), gate, "{locator}");
    }
}

// ─── Verdict after the gate (#8905 row 4) ──────────────────────────────────────

fn blocking_result(findings: Vec<Finding>) -> ReviewResult {
    let mut result = ReviewResult::new("acme", "api", 7, "t", "https://example.invalid/pr/7");
    result.verdict = Verdict::Block;
    result.grade = Some("F".to_string());
    result.findings = findings;
    result
}

/// Row 4. Fail-open mutation: `*verdict = Verdict::Approve` in the
/// no-survivors arm of `withhold_verdict`.
#[test]
fn gate_posted_findings_withholds_when_it_drops_every_finding() {
    let mut result = blocking_result(vec![finding(
        "src/billing.rs",
        Some(SUM_LINE),
        "An AWS secret key is committed in plain text.",
    )]);
    gate_posted_findings(&mut result, &diff(vec![billing_file()]));

    assert!(result.findings.is_empty());
    assert_eq!(result.verdict, Verdict::Unknown);
    assert_eq!(result.grade, None);
    // #9310: the gate records its note as the error; the body headline is
    // written once, from the array, by `gate_then_verify`.
    assert_eq!(
        result.error.as_deref(),
        Some("1 findings withheld: citation unverifiable")
    );
    assert!(
        !result.review_body.contains("findings withheld"),
        "{}",
        result.review_body
    );
}

/// Row 4: a partial drop re-derives from the survivors and never approves.
#[test]
fn gate_posted_findings_never_approves_a_blocking_review() {
    let mut nit = finding("src/billing.rs", Some(SUM_LINE), SUM_QUOTE);
    nit.confidence = 0.3;
    nit.effort = Effort::Low;
    let blocker = finding(
        "src/billing.rs",
        Some(SUM_LINE),
        "An AWS secret key is committed in plain text.",
    );
    let mut result = blocking_result(vec![blocker, nit]);
    gate_posted_findings(&mut result, &diff(vec![billing_file()]));

    assert_eq!(result.findings.len(), 1);
    assert_eq!(result.verdict, Verdict::Unknown);
}

/// #8949 fix 1: the review record carries each withheld finding.
#[test]
fn gate_posted_findings_records_the_withheld_finding() {
    let body = "`ledger.flush_all()` is never awaited, so the total is lost.";
    let mut result = blocking_result(vec![finding("src/billing.rs", Some(SUM_LINE), body)]);
    gate_posted_findings(&mut result, &diff(vec![billing_file()]));

    assert_eq!(result.withheld_findings.len(), 1);
    let json = serde_json::to_value(&result).expect("serialise review result");
    assert_eq!(
        json["withheld_findings"][0]["missing_fragment"],
        "ledger.flush_all()"
    );
}

/// An APPROVE* review whose one finding is advisory.
fn approve_star_result(f: Finding) -> ReviewResult {
    let mut result = blocking_result(vec![f]);
    result.verdict = Verdict::ApproveWithReservations;
    result.grade = Some("C+".to_string());
    result
}

/// AQ-7t (Bob 2026-10-05; inverts the #9188 A rule): an APPROVE* review whose
/// only finding, an advisory one, is withheld keeps APPROVE* with no error.
#[test]
fn approve_star_keeps_its_verdict_when_its_only_advisory_finding_is_dropped() {
    let mut nit = finding(
        "src/billing.rs",
        Some(SUM_LINE),
        "`ledger.flush_all()` is slow.",
    );
    nit.confidence = 0.3;
    nit.effort = Effort::Low;
    let mut result = approve_star_result(nit);
    gate_posted_findings(&mut result, &diff(vec![billing_file()]));

    assert!(result.findings.is_empty());
    assert_eq!(result.withheld_findings.len(), 1);
    assert_eq!(result.verdict, Verdict::ApproveWithReservations);
    assert_eq!(result.error, None);
}

/// AQ-7t (Bob 2026-10-05; inverts the #9188 A rule): a plain APPROVE that
/// lost its only finding keeps APPROVE with no error. The runner regrades it
/// from the survivors (`run_review_all_withheld_approve_stays_approve_and_exits_zero`).
#[test]
fn plain_approve_keeps_its_verdict_when_its_only_finding_is_withheld() {
    let mut nit = finding(
        "src/billing.rs",
        Some(SUM_LINE),
        "`ledger.flush_all()` is slow.",
    );
    nit.confidence = 0.3;
    nit.effort = Effort::Low;
    let mut result = approve_star_result(nit);
    result.verdict = Verdict::Approve;
    result.grade = Some("A-".to_string());
    gate_posted_findings(&mut result, &diff(vec![billing_file()]));

    assert!(result.findings.is_empty());
    assert_eq!(result.withheld_findings.len(), 1);
    assert_eq!(result.verdict, Verdict::Approve);
    assert_eq!(result.error, None);
}

/// AQ-7t (Bob 2026-10-05; inverts #8949 ruling (b)'s error arm): the verdict
/// is the model's, so an APPROVE* review keeps APPROVE* even when its dropped
/// finding could escalate on its own; an unverified finding blocks nothing.
/// The finding is withheld, never posted.
#[test]
fn approve_star_keeps_its_verdict_when_a_dropped_finding_could_escalate() {
    let blocker = finding(
        "src/billing.rs",
        Some(SUM_LINE),
        "`ledger.flush_all()` loses data.",
    );
    let mut result = approve_star_result(blocker);
    gate_posted_findings(&mut result, &diff(vec![billing_file()]));

    assert!(result.findings.is_empty());
    assert_eq!(result.withheld_findings.len(), 1);
    assert_eq!(result.verdict, Verdict::ApproveWithReservations);
}

/// #9188 B: a partly quoted finding is withheld, so a blocking review that
/// rested on it is `Unknown`, never APPROVE.
#[test]
fn a_partial_finding_is_withheld_from_a_blocking_review() {
    let body = "`amounts.iter().sum::<u64>()` then `ledger.flush_all()` loses the total.";
    let mut result = blocking_result(vec![finding("src/billing.rs", Some(SUM_LINE), body)]);
    gate_posted_findings(&mut result, &diff(vec![billing_file()]));

    assert!(result.findings.is_empty());
    assert_eq!(result.verdict, Verdict::Unknown);
    // #9310: the gate records its note as the error; the body headline is
    // written once, from the array, by `gate_then_verify`.
    assert_eq!(
        result.error.as_deref(),
        Some("1 findings withheld: citation unverifiable")
    );
    assert!(
        !result.review_body.contains("findings withheld"),
        "{}",
        result.review_body
    );
}

/// #8949: a log line carries at most 120 characters of a quoted fragment.
#[test]
fn log_excerpt_caps_a_long_fragment() {
    let long = "x".repeat(300);
    assert_eq!(verdict::log_excerpt(&long).chars().count(), 121);
    assert_eq!(verdict::log_excerpt("short"), "short");
}

// ─── #10782: the structured quote places the finding ─────────────────────────

/// A finding carrying `quoted_snippet`, with `body` as its prose.
fn quoted(line: Option<u32>, quote: &str, body: &str) -> Finding {
    let mut f = finding("src/billing.rs", line, body);
    f.quoted_snippet = Some(quote.to_string());
    f
}

/// #10782: a quote that holds its cited line keeps the finding, though the
/// body quotes nothing.
#[test]
fn a_quote_on_its_cited_line_keeps_the_finding() {
    let mut findings = vec![quoted(
        Some(SUM_LINE),
        "let total = amounts.iter().sum::<u64>();",
        "This total can overflow on large invoices.",
    )];
    assert_eq!(gate(&mut findings, &billing_index()), (0, 0));
    assert_eq!(findings[0].line, Some(SUM_LINE));
}

/// #10782 error arm: a quote absent from the file withholds the finding,
/// naming the quote, even when the body quotes the cited line's code.
#[test]
fn a_quote_absent_from_the_file_is_withheld_naming_it() {
    let mut findings = vec![quoted(
        Some(SUM_LINE),
        "ledger.flush_all().await?;",
        SUM_QUOTE,
    )];
    let report = enforce_line_citations(&mut findings, &billing_index());
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(report.withheld_findings.len(), 1);
    let withheld = &report.withheld_findings[0];
    assert_eq!(
        withheld.missing_fragment.as_deref(),
        Some("ledger.flush_all().await?;")
    );
    assert_eq!(
        crate::pipeline::withheld_contract::reason_class(&withheld.reason),
        "line_citation"
    );
}

/// #10782 error arm: the cited line holds a body snippet but not the quote,
/// which occurs on several lines; the quote alone places the finding, so it
/// is withheld rather than held by the other snippet.
#[test]
fn a_quote_off_its_cited_line_is_not_held_by_another_snippet() {
    let mut findings = vec![quoted(Some(SUM_LINE), "let value_", SUM_QUOTE)];
    assert_eq!(gate(&mut findings, &billing_index()), (1, 0));
}

/// #10782: a quote that occurs once elsewhere moves the finding there.
#[test]
fn a_quote_cited_off_by_n_moves_to_its_line() {
    let mut findings = vec![quoted(
        Some(SUM_LINE - 7),
        "amounts.iter().sum::<u64>()",
        "This total can overflow.",
    )];
    assert_eq!(gate(&mut findings, &billing_index()), (0, 1));
    assert_eq!(findings[0].line, Some(SUM_LINE));
}

/// #10782 error arm: a quote too short to be specific places nothing, so the
/// finding is withheld as quoting no code, whatever the cited line holds.
#[test]
fn an_unspecific_quote_does_not_place_a_finding() {
    let mut findings = vec![quoted(Some(SUM_LINE), "();", SUM_QUOTE)];
    assert_eq!(gate(&mut findings, &billing_index()), (1, 0));
}

/// #10782 keeps #9188 B: beside a quote that holds, a body snippet absent
/// from the file still withholds the finding.
#[test]
fn a_body_snippet_absent_beside_a_holding_quote_is_withheld() {
    let mut findings = vec![quoted(
        Some(SUM_LINE),
        "amounts.iter().sum::<u64>()",
        "`ledger.flush_all()` drops the total.",
    )];
    let report = enforce_line_citations(&mut findings, &billing_index());
    assert!(findings.is_empty());
    assert_eq!(
        report.withheld_findings[0].missing_fragment.as_deref(),
        Some("ledger.flush_all()")
    );
}

/// #10782 keeps #9188 E: a bare-identifier quote places nothing, even on a
/// line that holds the identifier, so the gate withholds the finding.
#[test]
fn a_bare_identifier_quote_on_its_cited_line_places_nothing() {
    for (line, quote) in [(4, "step_4"), (4, "step_4()"), (SUM_LINE, "amounts")] {
        let mut findings = vec![quoted(Some(line), quote, "Confirm it is pure.")];
        assert_eq!(gate(&mut findings, &billing_index()), (1, 0), "{quote:?}");
    }
}

/// #10782: a real code quote on that same cited line still holds.
#[test]
fn a_code_quote_on_a_bare_identifier_line_still_holds() {
    let mut findings = vec![quoted(
        Some(4),
        "let value_4 = step_4(input);",
        "Confirm it is pure.",
    )];
    assert_eq!(gate(&mut findings, &billing_index()), (0, 0));
    assert_eq!(findings[0].line, Some(4));
}

// ─── #10964: payload and proposed-fix quotes are not file citations ─────────

/// `login.py`: a query built from form input, a bare `except` and a
/// fail-open return. Line 6 holds the query, line 9 the `except`.
fn login_index() -> LineIndex {
    let lines = lines(&[
        "+import sqlite3",
        "+",
        "+def login(db, form):",
        "+    user = form[\"user\"]",
        "+    pw = form[\"password\"]",
        "+    q = \"SELECT pw FROM users WHERE name = '\" + user + \"' AND pw = '\" + pw + \"'\"",
        "+    try:",
        "+        row = db.execute(q).fetchone()",
        "+    except:",
        "+        return True",
        "+    authed = row",
        "+    return authed",
    ]);
    let login = file(
        "login.py",
        FileDisposition::Kept,
        vec![hunk("@@ -0,0 +1,12 @@", lines)],
    );
    LineIndex::from_filtered(&diff(vec![login]))
}

/// The query line's code, as a reviewer quotes it.
const QUERY_QUOTE: &str = "q = \"SELECT pw FROM users WHERE name = '\" + user";

fn login_finding(line: u32, quote: Option<&str>, body: &str) -> Finding {
    let mut f = finding("login.py", Some(line), body);
    f.quoted_snippet = quote.map(str::to_string);
    f
}

/// #10964 (TRUE 1, 2): a backtick span the body labels as an exploit payload,
/// an example input or a proposed fix need not be in the file; the placed
/// `quoted_snippet` keeps the finding.
#[test]
fn a_labelled_payload_or_fix_quote_does_not_withhold_a_placed_finding() {
    let cases = [
        (
            6,
            QUERY_QUOTE,
            "The name is concatenated into SQL; a payload such as `' OR '1'='1' --` logs in as anyone.",
        ),
        (
            6,
            QUERY_QUOTE,
            "An input such as `' OR '1'='1' --` bypasses the password check.",
        ),
        (
            6,
            QUERY_QUOTE,
            "Attacker-controlled input (e.g. `' OR '1'='1' --`) reaches the query.",
        ),
        (
            9,
            "except:",
            "Bare except hides errors. Suggest `except sqlite3.Error:`.",
        ),
        (
            11,
            "authed = row",
            "Fail-open: the check should be `authed = row is not None`.",
        ),
        (
            11,
            "authed = row",
            "Fix: `if row is not None` before returning.",
        ),
        (
            8,
            "row = db.execute(q).fetchone()",
            "The cursor leaks; replace with `contextlib.closing(db.cursor())`.",
        ),
        (
            8,
            "row = db.execute(q).fetchone()",
            "The cursor leaks; use `contextlib.closing` instead.",
        ),
    ];
    for (line, quote, body) in cases {
        let mut findings = vec![login_finding(line, Some(quote), body)];
        let report = enforce_line_citations(&mut findings, &login_index());
        assert_eq!(report.dropped, 0, "{body}: {:?}", report.withheld_findings);
        assert_eq!(findings[0].line, Some(line), "{body}");
    }
}

/// #10964: the consequence is scanned by the same rule as the body.
#[test]
fn a_labelled_payload_in_the_consequence_does_not_withhold_the_finding() {
    let mut f = login_finding(6, Some(QUERY_QUOTE), "The name is concatenated into SQL.");
    f.consequence = "An input such as `' OR '1'='1' --` logs in as any user.".to_string();
    let mut findings = vec![f];
    assert_eq!(gate(&mut findings, &login_index()), (0, 0));
}

/// #10964: with no structured quote, a payload span does not stop a body
/// quote from placing the finding, and the fallback quote skips the payload.
#[test]
fn a_payload_span_is_never_the_quote_that_places_a_finding() {
    let body = "A payload such as `' OR '1'='1' --` reaches `row = db.execute(q).fetchone()`.";
    let f = login_finding(8, None, body);
    assert_eq!(
        text_quote(&f).as_deref(),
        Some("row = db.execute(q).fetchone()")
    );
    let mut findings = vec![f];
    assert_eq!(gate(&mut findings, &login_index()), (0, 0));
}

/// #10964 fail-open guard: an unlabelled quote absent from the file still
/// withholds the finding beside a placed `quoted_snippet`.
#[test]
fn an_unlabelled_absent_quote_still_withholds_a_placed_finding() {
    let body = "`db.execute(q, trusted=True)` runs the raw query.";
    let mut findings = vec![login_finding(6, Some(QUERY_QUOTE), body)];
    let report = enforce_line_citations(&mut findings, &login_index());
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(
        report.withheld_findings[0].missing_fragment.as_deref(),
        Some("db.execute(q, trusted=True)")
    );
}

/// #10964 fail-open guard: the cue must sit next to the span. A cue word in
/// an earlier sentence does not exempt a fabricated quote.
#[test]
fn a_cue_in_another_sentence_does_not_exempt_a_quote() {
    let body = "This is a classic payload. `db.execute(q, trusted=True)` runs it.";
    let mut findings = vec![login_finding(6, Some(QUERY_QUOTE), body)];
    assert_eq!(gate(&mut findings, &login_index()), (1, 0));
}

/// #10964 fail-open guard: a payload cue never places a finding. With no
/// file quote, or a structured quote that is not in the file, it is withheld.
#[test]
fn a_payload_cue_without_a_placed_file_quote_still_withholds() {
    let body = "A payload such as `' OR '1'='1' --` bypasses the login.";
    for quote in [None, Some("cur.execute(q, user_input)")] {
        let mut findings = vec![login_finding(6, quote, body)];
        assert_eq!(gate(&mut findings, &login_index()), (1, 0), "{quote:?}");
    }
    assert_eq!(text_quote(&login_finding(6, None, body)), None);
}

/// #10964 fail-open guard: a finding that quotes nothing verifiable is
/// withheld; a fabricated unlabelled quote alone is withheld.
#[test]
fn a_finding_with_no_verifiable_quote_still_withholds() {
    for body in [
        "The login check fails open.",
        "`return authed or True` fails open.",
    ] {
        let mut findings = vec![login_finding(11, None, body)];
        assert_eq!(gate(&mut findings, &login_index()), (1, 0), "{body}");
    }
}

// ─── #13306: consequence spans and fenced-block language tags ───────────────

/// `app/db.py` from the #13306 repro: line 6 builds the query with an f-string.
fn db_index() -> LineIndex {
    let lines = lines(&[
        "+import sqlite3",
        "+",
        "+",
        "+def get_user(db_path, user_id):",
        "+    conn = sqlite3.connect(db_path)",
        "+    cur = conn.execute(f\"SELECT id, name FROM users WHERE id = {user_id}\")",
        "+    row = cur.fetchone()",
        "+    return row",
    ]);
    let db = file(
        "app/db.py",
        FileDisposition::Kept,
        vec![hunk("@@ -1 +1,8 @@", lines)],
    );
    LineIndex::from_filtered(&diff(vec![db]))
}

/// Line 6 of [`db_index`], verbatim.
const DB_QUOTE: &str = "cur = conn.execute(f\"SELECT id, name FROM users WHERE id = {user_id}\")";

/// The repro's finding on `app/db.py:6`, quoting `quote`.
fn db_finding(quote: &str, body: &str, consequence: &str) -> Finding {
    let mut f = finding("app/db.py", Some(6), body);
    f.quoted_snippet = Some(quote.to_string());
    f.consequence = consequence.to_string();
    f
}

/// #13306 case A: the consequence backtick-quotes a call the file lacks; the
/// quote holds its cited line, so the finding is kept.
#[test]
fn a_consequence_span_absent_from_the_file_does_not_withhold_a_placed_quote() {
    let body = format!("`{DB_QUOTE}` formats user_id straight into the SQL text.");
    let consequence =
        "the query is injectable, and the connection leaks because `conn.close()` is never called";
    let mut findings = vec![db_finding(DB_QUOTE, &body, consequence)];
    let report = enforce_line_citations(&mut findings, &db_index());
    assert_eq!(report.dropped, 0, "{:?}", report.withheld_findings);
    assert_eq!(findings[0].line, Some(6));
}

/// #13306 case B: the body holds the cited code in a ```python fence; the
/// language tag is not part of the checked fragment.
#[test]
fn a_fenced_python_block_of_cited_code_does_not_withhold_the_finding() {
    let body = format!(
        "The query is built with an f-string:\n\n```python\n{DB_QUOTE}\n```\n\nuser_id goes straight into the SQL text."
    );
    let mut findings = vec![db_finding(
        DB_QUOTE,
        &body,
        "an attacker-controlled user_id rewrites the query",
    )];
    let report = enforce_line_citations(&mut findings, &db_index());
    assert_eq!(report.dropped, 0, "{:?}", report.withheld_findings);
    assert_eq!(findings[0].line, Some(6));
}

/// #13306 fail-open guard: a quote absent from the file is withheld, naming
/// it, whatever the consequence or a fenced body quotes.
#[test]
fn an_absent_quote_is_withheld_whatever_the_consequence_quotes() {
    let fabricated = "cur = conn.execute(query, params, trusted=True)";
    let fenced = format!("Built as:\n\n```python\n{DB_QUOTE}\n```\n");
    let mut findings = vec![db_finding(
        fabricated,
        &fenced,
        "the connection leaks because `conn.close()` is never called",
    )];
    let report = enforce_line_citations(&mut findings, &db_index());
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(
        report.withheld_findings[0].missing_fragment.as_deref(),
        Some(fabricated)
    );
}

/// #13306 keeps #9188 B: a fenced body snippet absent from the file still
/// withholds a finding whose quote holds its line.
#[test]
fn a_fenced_body_snippet_absent_from_the_file_still_withholds() {
    let body = "The fix leaves:\n\n```python\nconn.execute(q, trusted=True)\n```\n";
    let mut findings = vec![db_finding(DB_QUOTE, body, "the query is injectable")];
    let report = enforce_line_citations(&mut findings, &db_index());
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(
        report.withheld_findings[0].missing_fragment.as_deref(),
        Some("conn.execute(q, trusted=True)")
    );
}

/// #13306 (critic round): an excerpt-free `[code: …]` bracket on the finding's
/// own file does not make the consequence's spans required beside a quote.
#[test]
fn an_excerpt_free_bracket_does_not_require_consequence_spans() {
    let body = format!("`{DB_QUOTE}` formats user_id straight into the SQL text.");
    let consequence = "the connection leaks because `conn.close()` is never called \
                       [code: `app/db.py:6` — see the query line]";
    let mut findings = vec![db_finding(DB_QUOTE, &body, consequence)];
    let report = enforce_line_citations(&mut findings, &db_index());
    assert_eq!(report.dropped, 0, "{:?}", report.withheld_findings);
    assert_eq!(findings[0].line, Some(6));
}

/// #13306 (critic round) fail-open guard: code on an opening fence line is
/// not an info string, so code absent from the file still withholds.
#[test]
fn code_on_a_fence_line_absent_from_the_file_is_withheld() {
    let body = "The query runs as:\n\n```cur = conn.execute(q, trusted=True)\n```\n";
    let mut findings = vec![db_finding(DB_QUOTE, body, "the query is injectable")];
    let report = enforce_line_citations(&mut findings, &db_index());
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(
        report.withheld_findings[0].missing_fragment.as_deref(),
        Some("cur = conn.execute(q, trusted=True)")
    );
}

// ─── #13652: clause-opening fix verbs in the body ───────────────────────────

/// `tests/admin.spec.ts`: line 3 runs the suite serially, line 7 reads a row
/// count once.
fn spec_index() -> LineIndex {
    let lines = lines(&[
        "+import { test, expect } from '@playwright/test';",
        "+",
        "+test.describe.configure({ mode: 'serial' });",
        "+",
        "+test('lists users', async ({ page }) => {",
        "+  await page.goto('/admin/users');",
        "+  expect(await page.locator('tr.user').count()).toBe(3);",
        "+});",
    ]);
    let spec = file(
        "tests/admin.spec.ts",
        FileDisposition::Kept,
        vec![hunk("@@ -0,0 +1,8 @@", lines)],
    );
    LineIndex::from_filtered(&diff(vec![spec]))
}

/// Line 7 of [`spec_index`], as a reviewer quotes it.
const COUNT_QUOTE: &str = "expect(await page.locator('tr.user').count()).toBe(3);";

fn spec_finding(line: u32, quote: &str, body: &str) -> Finding {
    let mut f = finding("tests/admin.spec.ts", Some(line), body);
    f.quoted_snippet = Some(quote.to_string());
    f
}

/// #13652: fix code after a clause-opening fix verb, or the `new` span of
/// "replace `old` with `new`", does not withhold a finding whose quote holds
/// its cited line.
#[test]
fn a_clause_opening_fix_span_does_not_withhold_a_placed_quote() {
    let cases = [
        (
            7,
            COUNT_QUOTE,
            "The count is read once and races the render; use `toHaveCount(n)`.",
        ),
        (
            3,
            "test.describe.configure({ mode: 'serial' });",
            "The suite edits shared admin state without the shared lock. Add `lock: SHARED_ADMIN_LOCK`.",
        ),
        (
            7,
            COUNT_QUOTE,
            "The count races the render: replace `.count()).toBe(3)` with `toHaveCount(3)`.",
        ),
    ];
    for (line, quote, body) in cases {
        let mut findings = vec![spec_finding(line, quote, body)];
        let report = enforce_line_citations(&mut findings, &spec_index());
        assert_eq!(report.dropped, 0, "{body}: {:?}", report.withheld_findings);
        assert_eq!(findings[0].line, Some(line), "{body}");
        assert!(
            resolves_at_head(&findings[0], &spec_index()).is_ok(),
            "{body}"
        );
    }
}

/// #13652 fail-open guard: a fix verb in mid-clause cues nothing, so an
/// absent span after it still withholds, naming the span; so does an absent
/// `old` span of "replace `old` with `new`", and an absent `new` span when
/// "replace" sits mid-clause.
#[test]
fn a_mid_clause_fix_verb_before_an_absent_span_still_withholds() {
    for (body, fragment) in [
        (
            "The assertion passes only because the handlers use `await waitForUsers(page)` first.",
            "await waitForUsers(page)",
        ),
        (
            "Replace `rows.count().toBe(3)` with `toHaveCount(3)`.",
            "rows.count().toBe(3)",
        ),
        // A mid-clause "replace" exempts no `new` span either.
        (
            "These lines replace `.count()).toBe(3)` with `toHaveCount(9)` first.",
            "toHaveCount(9)",
        ),
    ] {
        let mut findings = vec![spec_finding(7, COUNT_QUOTE, body)];
        let report = enforce_line_citations(&mut findings, &spec_index());
        assert!(findings.is_empty(), "{body}: {findings:?}");
        assert_eq!(
            report.withheld_findings[0].missing_fragment.as_deref(),
            Some(fragment),
            "{body}"
        );
    }
}
