//! Text folding for a reader's search and typeahead (#14392).
//!
//! Why: `bundle::paths::fold_key` keeps accents, because two titles that
//! differ in an accent are two names. A person typing a query expects `jose`
//! to find `José`, so search needs a second, looser fold.
//! What: [`fold_search`] decomposes, drops combining marks and folds case.
//! Letters with a stroke or a ligature, which do not decompose, map to their
//! plain letters. [`fold_search_char`] folds one character, so a caller can
//! map a match back to the original text.
//! Test: `accents_case_and_strokes_fold_away`.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// Append the search fold of `c` to `out`; a combining mark appends nothing.
/// Test: `accents_case_and_strokes_fold_away`.
pub fn fold_search_char(c: char, out: &mut String) {
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
        return;
    }
    for d in std::iter::once(c).nfd().filter(|d| !is_combining_mark(*d)) {
        match d {
            'ø' | 'Ø' => out.push('o'),
            'ł' | 'Ł' => out.push('l'),
            'đ' | 'Đ' | 'ð' | 'Ð' => out.push('d'),
            'æ' | 'Æ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            // Upper then lower, as `fold_key`: `ß` meets `ss`.
            _ => out.extend(d.to_uppercase().flat_map(char::to_lowercase)),
        }
    }
}

/// The search fold of `s`. Test: `accents_case_and_strokes_fold_away`.
pub fn fold_search(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        fold_search_char(c, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: a composed and a decomposed accent, case and strokes must not
    /// decide whether a query finds a title.
    /// What: pairs that must fold alike.
    /// Test: self-contained.
    #[test]
    fn accents_case_and_strokes_fold_away() {
        assert_eq!(fold_search("José"), "jose");
        assert_eq!(fold_search("Jose\u{301}"), "jose");
        assert_eq!(fold_search("ŁÓDŹ"), "lodz");
        assert_eq!(fold_search("Straße Ærø"), "strasse aero");
    }
}
