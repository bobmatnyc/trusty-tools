//! The token estimate (`tokens_est`) every command reports (#13630).
//!
//! Why: `open` picks full text or summary from this number, and the old
//! rule, characters / 4, misread converted documents. Laid-out PDFs carry
//! runs of padding spaces that a tokenizer folds almost for free, so they
//! read 1.9 to 2.6 times too high; DOCX with long identifiers read 38% low.
//! No tokenizer is linked, so the count stays an estimate.
//!
//! What: [`estimate_tokens`] counts pieces the way a BPE pre-tokenizer
//! splits text. Weights, in tokens: a run of letters 1, plus 0.2 per letter
//! past the sixth; a run of digits 1 per three digits; each other
//! non-space character 1; a whitespace run holding a newline 0.25; any other
//! whitespace run 0. Fitted on the 19 documents of the 2026-12-16 benchmark
//! (trusty-summarizer `docs/bench/2026-12-16-summarizer`), against the
//! provider-counted prompt tokens: every document within 21%
//! (`examples/estimate_check.rs` re-runs that check).
//!
//! Test: `padding_spaces_cost_nothing`, `long_words_cost_more_than_short`,
//! `estimate_tracks_a_known_count`.

/// One token, in the units [`estimate_tokens`] sums in (1/20 token), so the
/// fractional weights add up exactly.
const UNIT: u64 = 20;
/// A letter run's base cost.
const WORD: u64 = UNIT;
/// Each letter past [`SHORT_WORD`] letters.
const LONG_LETTER: u64 = 4;
/// Letters a run holds at its base cost.
const SHORT_WORD: u64 = 6;
/// Digits per token.
const DIGITS_PER_TOKEN: u64 = 3;
/// A whitespace run that holds a newline.
const NEWLINE_RUN: u64 = 5;

/// The pieces of a text that [`estimate_from`] weighs.
///
/// Why: #13630: the benchmark check stores these counts, not the
/// third-party text, so an integration test can run the real weights.
/// Test: `estimate_within_bound_per_format`, `split_matches_estimate_tokens`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Counts {
    /// Runs of letters.
    pub letter_runs: u64,
    /// Letters past the sixth, summed over all letter runs.
    pub long_letters: u64,
    /// Digit runs' tokens: each run's length / 3, rounded up, summed.
    pub digit_tokens: u64,
    /// Characters that are neither whitespace, letter nor digit.
    pub other: u64,
    /// Whitespace runs that hold a newline.
    pub newline_runs: u64,
}

/// Estimated model tokens of `text`.
///
/// Why: the one number `open`, `size`, `summarize` and the read hook
/// compare with `[read] full_max_tokens`.
/// What: [`estimate_from`] over [`count_pieces`]. 0 for empty text; never
/// more than the character count.
/// Test: `padding_spaces_cost_nothing`, `long_words_cost_more_than_short`,
/// `estimate_tracks_a_known_count`, `estimate_never_exceeds_chars`.
pub fn estimate_tokens(text: &str) -> usize {
    let tokens = estimate_from(&count_pieces(text));
    debug_assert!(tokens <= text.chars().count(), "an estimate above chars");
    tokens
}

/// Token units of `counts`, by the weights in the module docs, rounded up.
///
/// Test: `estimate_within_bound_per_format`, `split_matches_estimate_tokens`.
pub fn estimate_from(counts: &Counts) -> usize {
    let units = WORD * counts.letter_runs
        + LONG_LETTER * counts.long_letters
        + UNIT * counts.digit_tokens
        + UNIT * counts.other
        + NEWLINE_RUN * counts.newline_runs;
    units.div_ceil(UNIT) as usize
}

/// Splits `text` into the pieces the module docs describe.
///
/// Test: `split_matches_estimate_tokens`.
// #13630: split from estimate_tokens so the benchmark fixture holds counts only.
pub fn count_pieces(text: &str) -> Counts {
    let mut counts = Counts::default();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            let mut newline = c == '\n';
            while let Some(&n) = chars.peek().filter(|n| n.is_whitespace()) {
                newline |= n == '\n';
                chars.next();
            }
            if newline {
                counts.newline_runs += 1;
            }
        } else if c.is_alphabetic() {
            let mut len: u64 = 1;
            while chars.next_if(|n| n.is_alphabetic()).is_some() {
                len += 1;
            }
            counts.letter_runs += 1;
            counts.long_letters += len.saturating_sub(SHORT_WORD);
        } else if c.is_numeric() {
            let mut len: u64 = 1;
            while chars
                .next_if(|n| n.is_numeric() && !n.is_alphabetic())
                .is_some()
            {
                len += 1;
            }
            counts.digit_tokens += len.div_ceil(DIGITS_PER_TOKEN);
        } else {
            counts.other += 1;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_spaces_cost_nothing() {
        // #13630: a laid-out PDF line padded to 80 columns costs what the
        // bare words cost; chars / 4 counted the padding.
        let bare = "Network Working Group S. Bradner\n";
        let padded = format!("{:<80}\n", "Network Working Group              S. Bradner");
        assert_eq!(estimate_tokens(&padded), estimate_tokens(bare));
        assert!(estimate_tokens(&padded) < padded.len() / 4);
    }

    #[test]
    fn long_words_cost_more_than_short() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("the"), 1);
        assert_eq!(estimate_tokens("the cat sat"), 3);
        // 16 letters: 1 + 0.2 * 10 = 3.
        assert_eq!(estimate_tokens("abcdefghijklmnop"), 3);
        // Digits in threes, punctuation one each.
        assert_eq!(estimate_tokens("1234567"), 3);
        assert_eq!(estimate_tokens("a.b"), 3);
        // Four newlines runs: 1 token.
        assert_eq!(estimate_tokens("\n\n \n\t\n"), 1);
    }

    #[test]
    fn split_matches_estimate_tokens() {
        for s in ["", "the cat", "abcdefghij", "1234567 a.b\n\n", "é_x 4"] {
            assert_eq!(estimate_tokens(s), estimate_from(&count_pieces(s)), "{s:?}");
        }
        let want = Counts {
            letter_runs: 2,
            long_letters: 3,
            digit_tokens: 2,
            other: 1,
            newline_runs: 1,
        };
        assert_eq!(count_pieces("hello worldwide 1234\n!"), want);
    }

    #[test]
    fn estimate_never_exceeds_chars() {
        for s in ["x", "x\n", "!!!", "é", "a1", "_", "\u{0}\u{0}"] {
            assert!(estimate_tokens(s) <= s.chars().count(), "{s:?}");
        }
    }

    #[test]
    fn estimate_tracks_a_known_count() {
        // #13630: a JSON line with a base64url value, the DOCX shape chars / 4
        // read 38% low. 106 characters: chars / 4 says 27.
        let line = r#"{"kty":"RSA","n":"0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc"}"#;
        assert_eq!(estimate_tokens(line), 44);
    }
}
