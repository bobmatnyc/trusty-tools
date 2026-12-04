//! The script's account rule: `grep -o '"emailAddress": *"[^"]*"' | head -1`
//! then `sed 's/.*: *"\(.*\)"/\1/'` (#12030 P3a, Architect ruling Q5).
//!
//! Why: the cache's first line is the logged-in account, and the poller
//! keys readings by it; the port keeps the script's text rule, not
//! `detect_account`'s JSON path, so the line stays byte-identical.
//! What: [`account_in`] finds the first match line by line, leftmost
//! within a line: `"emailAddress":`, any spaces, `"`, the bytes up to the
//! next `"` on that line. The sed step always returns those bytes (the
//! value holds no `"`, so the last `: *"` the greedy `.*` can reach is the
//! one before the value). [`account`] reads the file; a missing or
//! unreadable file gives the empty account.
//! Test: `account_rule_table_matches_the_shell`,
//! `account_rule_differs_from_detect_account`.

use std::path::Path;

/// The fixed head of a match.
const KEY: &[u8] = b"\"emailAddress\":";

/// The account in `text` by the script's rule; empty when nothing matches.
pub fn account_in(text: &[u8]) -> &[u8] {
    for line in text.split(|b| *b == b'\n') {
        let mut from = 0;
        while let Some(i) = find(&line[from..], KEY) {
            let start = from + i;
            let mut j = start + KEY.len();
            while line.get(j) == Some(&b' ') {
                j += 1;
            }
            if line.get(j) == Some(&b'"') {
                let value = &line[j + 1..];
                if let Some(end) = value.iter().position(|b| *b == b'"') {
                    return &value[..end];
                }
            }
            from = start + 1;
        }
    }
    &[]
}

/// The account in the file at `path`; empty when it cannot be read.
pub fn account(path: &Path) -> Vec<u8> {
    std::fs::read(path)
        .map(|t| account_in(&t).to_vec())
        .unwrap_or_default()
}

/// The offset of the first `needle` in `hay`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}
