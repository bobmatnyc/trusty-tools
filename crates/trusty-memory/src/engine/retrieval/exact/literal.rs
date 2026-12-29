//! One literal: an issue number, a plain number or an exact name (#14232).
//!
//! Why: recall looks up what the user typed exactly, so each token of a
//! question must be classed once, by fixed rules, before any search runs.
//! What: [`Literal`], and [`classify_name`] for the table of section 4.2 of
//! the hybrid recall design.
//! Test: `literal_tests`, `every_row_of_the_test_vector_table`.

use regex::Regex;
use std::sync::LazyLock;

use super::number::MAX_DIGITS;

/// What may stand next to a name in a memory, beyond the common rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum NameKind {
    /// No letter, digit or `_` directly before or after.
    Word,
    /// As `Word`, and no `-` either: hyphenated and file names.
    Hyphen,
    /// As `Hyphen`, and no `.` with a digit after it; the `v` is optional.
    Version,
    /// More hexadecimal characters may follow.
    Hex,
}

/// The class of a literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum LiteralKind {
    /// An issue number: found as `#N` or after a tracker word.
    Issue,
    /// A number typed alone: found in any form.
    Number,
    /// An exact name.
    Name(NameKind),
}

/// Longest name that is looked up, in bytes. A pasted key or a line of
/// minified code is longer; it is named as skipped (#14232).
pub(super) const MAX_NAME_BYTES: usize = 128;

/// Bytes of a skipped text that the answer names it by.
const SHORT_BYTES: usize = 40;

/// `text` as the answer names it when it was not looked up: cut with `…` when
/// it is longer than [`SHORT_BYTES`] and too long to look up.
/// Test: `a_very_long_token_is_skipped_and_named_in_short`.
pub(super) fn named_in_short(text: &str) -> String {
    if text.len() <= MAX_NAME_BYTES {
        return text.to_string();
    }
    format!("{}\u{2026}", &text[..text.floor_char_boundary(SHORT_BYTES)])
}

/// One literal of a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Literal {
    /// As the answer names it: `#5290`, `5290`, `PalaceHandle`.
    pub(super) shown: String,
    pub(super) kind: LiteralKind,
    /// What the matcher looks for: digits, or the name in [`fold`]ed characters
    /// without the leading `v` of a version.
    pub(super) needle: String,
}

impl Literal {
    /// The issue number `digits`.
    pub(super) fn issue(digits: &str) -> Self {
        Self {
            shown: format!("#{digits}"),
            kind: LiteralKind::Issue,
            needle: digits.to_string(),
        }
    }

    /// The plain number `digits`.
    pub(super) fn number(digits: &str) -> Self {
        Self {
            shown: digits.to_string(),
            kind: LiteralKind::Number,
            needle: digits.to_string(),
        }
    }

    /// The name `token`, matched as `kind`.
    pub(super) fn name(token: &str, kind: NameKind) -> Self {
        let lower: String = token.chars().flat_map(fold).collect();
        let needle = match kind {
            NameKind::Version => lower.strip_prefix('v').unwrap_or(&lower).to_string(),
            _ => lower,
        };
        Self {
            shown: token.to_string(),
            kind: LiteralKind::Name(kind),
            needle,
        }
    }

    /// Whether section 4.4 can call this literal common.
    ///
    /// What: a name, or a number of one or two digits.
    pub(super) fn may_be_common(&self) -> bool {
        match self.kind {
            LiteralKind::Name(_) => true,
            LiteralKind::Issue | LiteralKind::Number => self.needle.len() < 3,
        }
    }

    /// Whether `other` asks for the same thing.
    pub(super) fn same_as(&self, other: &Self) -> bool {
        self.kind == other.kind && self.needle == other.needle
    }
}

/// `c` as names are compared: in small letters, whatever stands around it.
///
/// Why: `str::to_lowercase` writes a capital sigma another way at the end of a
/// word, so a name could miss its own text (#14232). The question and the
/// memory both go through this one function.
/// Test: `a_literal_matches_its_own_text_in_any_case`.
pub(super) fn fold(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase().map(|l| match l {
        '\u{3c2}' => '\u{3c3}',
        other => other,
    })
}

/// Compile a pattern of this module; each is a constant covered by a test.
fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("the literal patterns are constants")
}

static UUID: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$"));
static VERSION: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i)^(v[0-9]+(\.[0-9]+)+|[0-9]+(\.[0-9]+){2,})([-+][0-9a-z][0-9a-z.+-]*)?$")
});
static HEX: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^[0-9a-f]{7,40}$"));
static UNDERSCORE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^_*[\p{L}\p{N}]+(_+[\p{L}\p{N}]+)+_*$"));
static FILE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^[~.]*/?([\p{L}\p{N}_.-]+/)*[\p{L}\p{N}_.-]{2,}\.[a-z][a-z0-9]{0,9}$")
});
static HYPHEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[\p{L}\p{N}_.]+(-[\p{L}\p{N}_.]+)+$"));
static INNER_CAPITAL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\p{Ll}\p{Lu}|\p{Lu}{2}\p{Ll}{2}"));
static LETTERS_DIGITS: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\p{L}[\p{L}\p{N}]{3,}$"));

/// The kind of the name `token`, or `None` when it is an ordinary word.
///
/// Why: section 4.2 lists what counts as a name. The order here only decides
/// which boundary rule applies when a token fits several rows.
/// What: `alone` is true when the token is the whole question, and `quoted`
/// when it stood in backticks. A plain number is never a name.
/// Test: `each_kind_of_name_is_recognised`, `ordinary_words_are_not_names`.
pub(super) fn classify_name(token: &str, quoted: bool, alone: bool) -> Option<NameKind> {
    let letters = token.chars().filter(|c| c.is_alphabetic()).count();
    let digits = token.chars().filter(|c| c.is_numeric()).count();
    if UUID.is_match(token) || (letters > 0 && digits > 0 && HEX.is_match(token)) {
        return Some(NameKind::Hex);
    }
    if VERSION.is_match(token) {
        return Some(NameKind::Version);
    }
    if token.contains("::")
        && token
            .split("::")
            .all(|p| p.chars().any(char::is_alphanumeric))
    {
        return Some(NameKind::Word);
    }
    if letters >= 3 && UNDERSCORE.is_match(token) {
        return Some(NameKind::Word);
    }
    if FILE.is_match(token) {
        return Some(NameKind::Hyphen);
    }
    let hyphenated = letters > 0 && HYPHEN.is_match(token);
    if hyphenated && (digits > 0 || quoted || alone) {
        return Some(NameKind::Hyphen);
    }
    if INNER_CAPITAL.is_match(token) || (digits > 0 && LETTERS_DIGITS.is_match(token)) {
        return Some(NameKind::Word);
    }
    // #14232: a number in backticks stays under the plain number rule.
    let number = letters == 0 && digits > 0;
    (quoted && !number && token.chars().count() >= 3).then_some(NameKind::Word)
}

/// Whether `token` is a plain number a question may ask for: 3 to 7 digits, no
/// leading zero.
pub(super) fn is_plain_number(token: &str) -> bool {
    (3..=MAX_DIGITS).contains(&token.len())
        && !token.starts_with('0')
        && token.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod literal_tests {
    use super::*;

    #[test]
    fn each_kind_of_name_is_recognised() {
        for (token, want) in [
            ("fuse_bm25_into_recall", NameKind::Word),
            ("TRUSTY_BM25_DAEMON", NameKind::Word),
            ("RoomGate::admits", NameKind::Word),
            ("PalaceHandle", NameKind::Word),
            ("HNSWIndex", NameKind::Word),
            ("GitHub", NameKind::Word),
            ("bm25", NameKind::Word),
            ("x86-64", NameKind::Hyphen),
            ("UTF-8", NameKind::Hyphen),
            ("v1.1.3", NameKind::Version),
            ("1.1.3-rc1", NameKind::Version),
            ("v2.1", NameKind::Version),
            ("620d0e4ee3", NameKind::Hex),
            ("6f9619ff-8b86-4011-b42d-00c04fc964ff", NameKind::Hex),
            ("candidates.rs", NameKind::Hyphen),
            ("tools/bm25.rs", NameKind::Hyphen),
        ] {
            assert_eq!(classify_name(token, false, false), Some(want), "{token}");
        }
        // Only in backticks, or only as the whole question.
        assert_eq!(
            classify_name("trusty-memory", true, false),
            Some(NameKind::Hyphen)
        );
        assert_eq!(
            classify_name("trusty-memory", false, true),
            Some(NameKind::Hyphen)
        );
        assert_eq!(classify_name("recall", true, false), Some(NameKind::Word));
    }

    #[test]
    fn ordinary_words_are_not_names() {
        for token in [
            "a_1",
            "PRs",
            "IDs",
            "10th",
            "e12",
            "2026-12-24",
            "read-only",
            "1.5",
            "5290123",
            "e.g",
            "trusty-memory",
            "recall",
            "#5290",
        ] {
            assert_eq!(classify_name(token, false, false), None, "{token}");
        }
        assert_eq!(classify_name("5290", true, false), None);
        assert_eq!(classify_name("ab", true, false), None);
    }
}
