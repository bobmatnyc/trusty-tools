//! The second evidence lookup, for when the first cited passage lacks the
//! answer (#13630).
//!
//! Why: in the 2026-12-16 benchmark (trusty-summarizer
//! `docs/bench/2026-12-16-summarizer`), three questions were wrong on every
//! run because the passage the model read did not hold the answer: it read
//! the front matter, a `find` window seven lines short, or the summary
//! alone. One more lookup, picked by a fixed rule rather than by the model,
//! is cheap to count and to test.
//!
//! What: [`follow_up`] takes the question's key terms (its words, as `find`
//! normalises them, less stop words and question words) and scores every
//! window of `window_lines` lines that starts on a line holding a key term
//! and shares no line with the passages already cited. A window scores the
//! sum, over the distinct key terms it holds, of `ln((n + 1) / (df + 0.5))`,
//! where `n` is the document's line count and `df` the lines holding the
//! term, so a rare term outweighs a common one. Two adjacent key terms
//! written as one word (`Common Crawl` as `CommonCrawl`) count as both. The
//! best `windows` windows, highest score first and then earliest, are served
//! with `context` lines either side, none overlapping another, in `find`'s
//! `"<n>: <text>"` form. `tokens_est` is [`estimate_tokens`] of that text,
//! the cost a savings row adds for the retry.
//!
//! Test: `tests/followup.rs`.

use serde::{Deserialize, Serialize};

use crate::find::{FIND_STOP, normalise, words};
use crate::text::{LineIndex, Span};
use crate::tokens::estimate_tokens;

/// Words that ask rather than name: dropped from a question's key terms.
const QUESTION_WORDS: &[&str] = &[
    "who",
    "whom",
    "whose",
    "what",
    "which",
    "when",
    "where",
    "why",
    "how",
    "did",
    "do",
    "does",
    "done",
    "according",
    "name",
    "named",
    "many",
    "much",
];

/// At most this many key terms are scored (one bit each).
const MAX_TERMS: usize = 64;

/// Bounds on a follow-up lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FollowUpOptions {
    /// At most this many windows are served.
    pub windows: usize,
    /// Lines per scored window.
    pub window_lines: usize,
    /// Lines served before and after each window.
    pub context: usize,
}

impl Default for FollowUpOptions {
    /// Three windows of three lines, one line of context: about what one
    /// `find` with three hits serves.
    fn default() -> Self {
        FollowUpOptions {
            windows: 3,
            window_lines: 3,
            context: 1,
        }
    }
}

/// One follow-up lookup's answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowUp {
    /// The question's key terms, as normalised.
    pub terms: Vec<String>,
    /// The served line ranges, best window first.
    pub spans: Vec<Span>,
    /// The served lines, each `"<n>: <text>"`, joined with `\n`.
    pub text: String,
    /// Estimated model tokens of `text`: the retry's cost.
    pub tokens_est: usize,
}

/// The key terms of `question`, in order, each once.
///
/// What: `find`'s words of the question, less `find`'s stop words, question
/// words (`who`, `which`, `according`, ...) and lone letters (the `s` of
/// `Llama 2's`); at most 64.
/// Test: `key_terms_drop_question_words`.
pub fn key_terms(question: &str) -> Vec<String> {
    let asking: Vec<String> = QUESTION_WORDS.iter().map(|w| normalise(w)).collect();
    let mut out: Vec<String> = Vec::new();
    for w in words(question) {
        let lone_letter = w.chars().count() == 1 && !w.chars().all(|c| c.is_ascii_digit());
        if FIND_STOP.contains(&w.as_str()) || asking.contains(&w) || lone_letter || out.contains(&w)
        {
            continue;
        }
        out.push(w);
        if out.len() == MAX_TERMS {
            break;
        }
    }
    out
}

/// The second lookup for `question` in `text`, avoiding the `cited` lines.
///
/// Why: see the module doc.
/// What: see the module doc. Postconditions: `spans.len() <= windows`;
/// every span lies inside the document and shares no line with another;
/// every scored window (the span less its context) shares no line with
/// `cited`; `tokens_est == estimate_tokens(&text)`. No key term, or no line
/// holding one, gives no span and empty text.
/// Test: `tests/followup.rs` (`benchmark_misses_on_fixtures`,
/// `benchmark_misses_on_full_texts`, `cited_lines_are_never_scored`,
/// `no_key_term_gives_an_empty_lookup`).
pub fn follow_up(text: &str, question: &str, cited: &[Span], opts: FollowUpOptions) -> FollowUp {
    let terms = key_terms(question);
    let index = LineIndex::new(text);
    let n = index.line_count();
    let mut out = FollowUp {
        terms,
        spans: Vec::new(),
        text: String::new(),
        tokens_est: 0,
    };
    if out.terms.is_empty() || n == 0 || opts.windows == 0 || opts.window_lines == 0 {
        return out;
    }
    let masks = line_masks(&index, &out.terms);
    let weights: Vec<f64> = (0..out.terms.len())
        .map(|t| {
            let df = masks.iter().filter(|m| *m & (1 << t) != 0).count();
            ((n + 1) as f64 / (df as f64 + 0.5)).ln()
        })
        .collect();
    let mut covered = vec![false; n + 1];
    for s in cited {
        // #13630: fill the cited range as a slice (clippy::needless_range_loop);
        // `get_mut` yields `None` for an empty or reversed span instead of panicking.
        if let Some(lines) = covered.get_mut(s.start.max(1)..=s.end.min(n)) {
            lines.fill(true);
        }
    }
    let mut scored: Vec<(f64, usize, usize)> = Vec::new();
    for start in 1..=n {
        let end = (start + opts.window_lines - 1).min(n);
        if masks[start - 1] == 0 || covered[start..=end].iter().any(|c| *c) {
            continue;
        }
        let mask = masks[start - 1..end].iter().fold(0u64, |a, m| a | m);
        let score: f64 = (0..out.terms.len())
            .filter(|t| mask & (1 << t) != 0)
            .map(|t| weights[t])
            .sum();
        if score > 0.0 {
            scored.push((score, start, end));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, start, end) in scored {
        let served = Span::new(
            start.saturating_sub(opts.context).max(1),
            (end + opts.context).min(n),
        );
        if out
            .spans
            .iter()
            .any(|s| served.start <= s.end && s.start <= served.end)
        {
            continue;
        }
        out.spans.push(served);
        if out.spans.len() == opts.windows {
            break;
        }
    }
    out.text = out
        .spans
        .iter()
        .flat_map(|s| s.start..=s.end)
        .map(|k| format!("{k}: {}", index.line(k).trim_end()))
        .collect::<Vec<_>>()
        .join("\n");
    out.tokens_est = estimate_tokens(&out.text);
    out
}

/// Per line, a bit per key term it holds. A word that is two adjacent key
/// terms run together (`commoncrawl`) sets both bits.
fn line_masks(index: &LineIndex<'_>, terms: &[String]) -> Vec<u64> {
    let joined: Vec<(String, u64)> = terms
        .windows(2)
        .enumerate()
        .map(|(i, p)| (format!("{}{}", p[0], p[1]), (1 << i) | (1 << (i + 1))))
        .collect();
    (1..=index.line_count())
        .map(|k| {
            let mut mask = 0u64;
            for w in words(index.line(k)) {
                if let Some(t) = terms.iter().position(|t| *t == w) {
                    mask |= 1 << t;
                }
                if let Some((_, bits)) = joined.iter().find(|(j, _)| *j == w) {
                    mask |= bits;
                }
            }
            mask
        })
        .collect()
}
