//! The size limits of an answer (#14392).
//!
//! Why: a tree holds files of up to 8 MiB, and a caller such as a phone
//! gateway takes at most 1 MiB. A reply over that could never be read.
//! What: a limit per part, chosen so that the parts of every answer together
//! stay under [`MAX_REPLY`]. Sizes are bytes as printed by `--json`, escapes
//! included.
//! Test: `super::tests::no_reply_is_over_the_limit`,
//! `super::tests::a_printed_length_is_the_length_printed`.

use serde::Serialize;

use super::cli::escaped;

/// One whole reply, its line end included.
pub(super) const MAX_REPLY: usize = 1024 * 1024;
/// The items of one page. The largest single item is a neighbour: 11 entries
/// with [`MAX_LISTED`] sources each, about 270 KiB. This holds while every
/// text of an item is cut at [`MAX_FIELD`] or at a number of characters; only
/// an id is whole, and the file system limits a path.
pub(super) const MAX_ITEMS: usize = 640 * 1024;
/// One piece of an entry's body.
pub(super) const MAX_BODY: usize = 64 * 1024;
/// All properties of an entry, and the value of one.
pub(super) const MAX_PROPERTIES: usize = 64 * 1024;
pub(super) const MAX_VALUE: usize = 16 * 1024;
/// A title, type, label, link or source field.
pub(super) const MAX_FIELD: usize = 2_000;
/// Sources of one entry, and candidates of one link.
pub(super) const MAX_LISTED: usize = 10;

/// The bytes `value` takes in a `--json` answer.
pub(super) fn printed_len<T: Serialize>(value: &T) -> usize {
    serde_json::to_string(value).map_or(0, |json| escaped(&json).len())
}

/// The bytes `c` takes inside a printed JSON string.
fn char_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if c.is_control() || crate::ask::mail::is_hidden_format(c) => 6 * c.len_utf16(),
        c => c.len_utf8(),
    }
}

/// The longest start of `s` that prints in at most `max` bytes.
/// Test: `super::tests::a_printed_length_is_the_length_printed`.
pub(super) fn prefix(s: &str, max: usize) -> &str {
    let mut bytes = 0;
    let end = s.char_indices().find(|(_, c)| {
        bytes += char_len(*c);
        bytes > max
    });
    end.map_or(s, |(at, _)| &s[..at])
}

/// `s`, or its start and `…` when it prints in more than `max` bytes.
pub(super) fn clip(s: &str, max: usize) -> String {
    if prefix(s, max).len() == s.len() {
        return s.to_string();
    }
    format!("{}…", prefix(s, max - '…'.len_utf8()))
}
