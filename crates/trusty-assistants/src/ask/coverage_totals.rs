//! Coverage totals: an answer states "N of M sources" only when a source
//! read in the ask states that total (#12881).
//!
//! Why: asked "how complete is your coverage? Cite sources.", a local model
//! answered "3 of 3 calendar sources" and "1 of 1 Architect queues", citing a
//! log that states no total. The figure reads as a measured coverage, so the
//! engine checks it against what the ask read, as #12831 checks paths.
//!
//! What, the whole rule:
//! - A coverage total is `N of M` or `N out of M` (whole numbers), then up to
//!   three words, then a source noun ([`SOURCE_NOUNS`]: source, calendar,
//!   queue, inbox, mailbox, file, document, doc, feed, account, channel,
//!   folder, log; singular or plural). None of the words between may be a
//!   [`STOP_WORDS`] word, so `1 of 2 options in the calendar` is not a total.
//!   Nothing else is a total: `1 of 2 options`, `page 1 of 3 available`, a
//!   date, `all 3 sources`.
//! - Text inside fenced code, inline code, a `>` quote line or a `"…"`/`“…”`
//!   quote is never read for a total ([`protected`]). A line with an odd
//!   number of `"` or `` ` `` shields no straight-quote or inline-code span.
//! - A total is kept byte for byte when the normalised text of a successful
//!   tool result of this ask holds the same normalised words (`3 of 3
//!   calendar sources`). A total the user's question states is not a source
//!   read, so it does not back a total.
//! - Any other total takes its whole clause with it: the clause (between
//!   sentence ends, `;`, `: ` and line ends, after any list bullet) becomes
//!   [`REMOVED`]. Removing only the numbers turns `Only 1 of 3 calendar
//!   sources responded` into a claim that they responded, so the clause goes.
//!   Then [`no_total_note`] is appended once, naming the files the ask's
//!   `okg_search` hits came from and any other tool that succeeded, in words
//!   ([`tool_label`]), and [`failed_note`] names the calls that failed.
//! - The rewrite holds no total, so checking a checked answer changes nothing.
//!
//! What it cannot catch: a total in other words (`all three calendars`,
//! `3/3 sources`, `every source`); a total whose noun is not a source noun
//! (`2 of 2 meetings`); a total a source states for something else in the
//! same words; a total between two `"` on one line that are not a quote
//! (`a 5" and a 6" screen`). A `okg_search` lead line (`3 files hold all 4 of
//! them`) is a search count and backs no total: its words never equal `N of
//! M <noun>`. The rest of a removed clause goes with the total.
//!
//! Test: `super::tests::coverage_totals_tests` — the whole module.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use super::live_state::{ToolCallRecord, fenced};
use super::okg_docs::normalize;
use super::okg_search::OKG_SEARCH_TOOL_NAME;
use super::source_tools::reads_nothing;

/// The nouns that make `N of M <noun>` a coverage claim about sources.
pub const SOURCE_NOUNS: &str = r"sources?|calendars?|queues?|inbox(?:es)?|mailbox(?:es)?|files?|documents?|docs?|feeds?|accounts?|channels?|folders?|logs?";

/// Words that break the tie between `N of M` and a later source noun.
pub const STOP_WORDS: &[&str] = &[
    "a", "across", "an", "and", "as", "at", "but", "by", "for", "from", "in", "into", "its", "my",
    "of", "on", "or", "our", "over", "per", "than", "that", "the", "their", "these", "this",
    "those", "to", "under", "with", "your",
];

/// What a clause holding an unbacked total becomes. It states no total and
/// no count, so it cannot claim what the clause did not.
pub const REMOVED: &str =
    "[coverage total removed: no source read in this ask states it; see the note below]";

/// `answer` with every clause holding a coverage total no successful tool
/// result states replaced by [`REMOVED`], and the notes appended; unchanged
/// when there is none.
///
/// Why: the one call site, in the ask engine after `source_labels`, so a
/// plain ask and a thread ask both get it before any log write.
/// What: applies the module rule; logs one line when it rewrites, never the
/// answer text.
/// Test: `super::tests::coverage_totals_tests::an_invented_coverage_total_is_dropped_and_the_sources_named`,
/// `super::tests::coverage_totals_tests::each_form_is_kept_or_rewritten_by_the_rule`,
/// `super::tests::coverage_totals_tests::a_partial_coverage_report_never_becomes_a_full_one`,
/// `super::tests::coverage_totals_tests::a_checked_answer_is_unchanged_by_a_second_check`.
pub fn checked(answer: &str, calls: &[ToolCallRecord]) -> String {
    // #13773: a call that reads nothing is no source read.
    let ok: Vec<&ToolCallRecord> = calls
        .iter()
        .filter(|c| c.ok && !reads_nothing(&c.name))
        .collect();
    let failed: Vec<&ToolCallRecord> = calls.iter().filter(|c| !c.ok).collect();
    let read: Vec<String> = ok
        .iter()
        .map(|c| format!(" {} ", normalize(&c.text)))
        .collect();
    let shield = protected(answer);
    let mut out = String::with_capacity(answer.len() + 128);
    let mut at = 0;
    for caps in claim_pattern().captures_iter(answer) {
        let (Some(whole), Some(between)) = (caps.get(0), caps.get(3)) else {
            continue;
        };
        let tied = between
            .as_str()
            .split_whitespace()
            .all(|w| !STOP_WORDS.contains(&w.to_lowercase().as_str()));
        let span = whole.range();
        let shielded = shield
            .iter()
            .any(|s| s.start < span.end && span.start < s.end);
        let said = format!(" {} ", normalize(whole.as_str()));
        if !tied || shielded || read.iter().any(|r| r.contains(&said)) {
            continue;
        }
        // #12881: the whole clause goes, so no partial count reads as a full one.
        let clause = clause_of(answer, &span);
        if clause.start < at {
            continue;
        }
        out.push_str(&answer[at..clause.start]);
        out.push_str(REMOVED);
        at = clause.end;
    }
    if at == 0 {
        return answer.to_string();
    }
    out.push_str(&answer[at..]);
    tracing::warn!("ask: a coverage total no source read states was removed");
    let mut note = no_total_note(&ok);
    if let Some(failed) = failed_note(&failed) {
        note = format!("{note} {failed}");
    }
    // #13237: before a closing thread-name line.
    super::writing::with_note(&out, &note)
}

/// The note appended after a total is removed: no source read states one,
/// then the sources the ask read, as `okg_search` hit paths and tool labels.
/// Test: `super::tests::coverage_totals_tests::an_invented_coverage_total_is_dropped_and_the_sources_named`,
/// `super::tests::coverage_totals_tests::a_tool_is_named_in_words`.
pub fn no_total_note(ok: &[&ToolCallRecord]) -> String {
    let mut read: Vec<String> = Vec::new();
    for call in ok {
        let names: Vec<String> = if call.name == OKG_SEARCH_TOOL_NAME {
            call.text
                .lines()
                .filter_map(hit_path)
                .map(|p| format!("`{p}`"))
                .collect()
        } else {
            vec![tool_label(&call.name)]
        };
        for name in names {
            if !read.contains(&name) {
                read.push(name);
            }
        }
    }
    let head = "Coverage: no source read in this ask states a total, so none is given.";
    if read.is_empty() {
        return format!("{head} No source was read in this ask.");
    }
    format!("{head} Sources read: {}.", read.join(", "))
}

/// The sentence naming the calls that failed, so a partial read stays
/// visible after its clause is removed; `None` when none failed.
/// Test: `super::tests::coverage_totals_tests::a_partial_coverage_report_never_becomes_a_full_one`.
pub fn failed_note(failed: &[&ToolCallRecord]) -> Option<String> {
    let mut names: Vec<String> = Vec::new();
    for call in failed {
        let name = tool_label(&call.name);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    (!names.is_empty()).then(|| format!("Calls that failed: {}.", names.join(", ")))
}

/// A tool name in words: `mcp__google_calendar__list_events` is `list
/// events (google calendar)`. The raw name only when no word is left.
/// Test: `super::tests::coverage_totals_tests::a_tool_is_named_in_words`.
pub fn tool_label(name: &str) -> String {
    let words = |s: &str| {
        s.split(['_', '-'])
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (server, tool) = name
        .strip_prefix("mcp__")
        .and_then(|rest| rest.rsplit_once("__"))
        .map_or(("", name), |(server, tool)| (server, tool));
    let (server, tool) = (words(server), words(tool));
    match (tool.is_empty(), server.is_empty()) {
        (true, _) => name.to_string(),
        (false, true) => tool,
        (false, false) => format!("{tool} ({server})"),
    }
}

/// The path of an `okg_search` hit line (`path:N: text`); `None` otherwise.
fn hit_path(line: &str) -> Option<String> {
    let (path, rest) = line.split_once(':')?;
    let (num, _) = rest.split_once(':')?;
    let plain = !path.is_empty() && !path.contains(char::is_whitespace);
    (plain && !num.is_empty() && num.chars().all(|c| c.is_ascii_digit())).then(|| path.to_string())
}

/// The clause of `answer` holding `span`: from the last sentence end, `;`,
/// `: ` or line end before it to the first one after it, less leading space,
/// a list bullet and trailing space.
fn clause_of(answer: &str, span: &Range<usize>) -> Range<usize> {
    static END: OnceLock<Regex> = OnceLock::new();
    static LEAD: OnceLock<Regex> = OnceLock::new();
    let end_pattern = END.get_or_init(|| {
        Regex::new(r"[.!?](?:[ \t\n]|$)|[;\n]|:[ \t]").expect("clause end is a valid static regex")
    });
    let lead = LEAD.get_or_init(|| {
        Regex::new(r"^[ \t]*(?:[-*+][ \t]+)?").expect("clause lead is a valid static regex")
    });
    let (mut start, mut end) = (0, answer.len());
    for m in end_pattern.find_iter(answer) {
        if m.end() <= span.start {
            start = m.end();
        } else if m.start() >= span.end {
            end = m.start();
            break;
        }
    }
    let skip = lead.find(&answer[start..span.start]).map_or(0, |m| m.end());
    let start = start + skip;
    start..start + answer[start..end].trim_end().len()
}

/// The byte ranges of `answer` no answer check reads: fenced code, inline
/// code, `>` quote lines and `"…"`/`“…”` quotes on one line.
/// Test: `super::tests::coverage_totals_tests::each_form_is_kept_or_rewritten_by_the_rule`,
/// `super::tests::coverage_totals_tests::an_odd_quote_shields_no_later_total`.
// #12881: `relayed_status` leaves the same spans alone.
pub(crate) fn protected(answer: &str) -> Vec<Range<usize>> {
    static INLINE: OnceLock<Regex> = OnceLock::new();
    let inline = INLINE.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*>[^\n]*|“[^“”\n]*”")
            .expect("protected pattern is a valid static regex")
    });
    let mut spans = fenced(answer);
    spans.extend(inline.find_iter(answer).map(|m| m.range()));
    // #12881: `"` and `` ` `` pair only on a line holding an even count of them,
    // so a stray mark never shields the text after it.
    let mut line_start = 0;
    for line in answer.split_inclusive('\n') {
        for mark in ['"', '`'] {
            let at: Vec<usize> = line.match_indices(mark).map(|(i, _)| i).collect();
            if at.len().is_multiple_of(2) {
                spans.extend(
                    at.chunks(2)
                        .map(|p| line_start + p[0]..line_start + p[1] + 1),
                );
            }
        }
        line_start += line.len();
    }
    spans
}

/// `N of M`, up to three words, then one or more source nouns. Group 2 is
/// `M`, group 3 the words between `M` and the first noun.
fn claim_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(&format!(
            r"(?i)\b(\d+)[ \t]+(?:out[ \t]+of|of)[ \t]+(\d+)((?:[ \t]+[a-z][a-z'-]*){{0,3}}?)[ \t]+(?:{SOURCE_NOUNS})(?:[ \t]+(?:{SOURCE_NOUNS}))*\b"
        ))
        .expect("claim pattern is a valid static regex")
    })
}
