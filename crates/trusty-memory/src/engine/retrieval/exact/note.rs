//! The sentence every surface prints about the exact lookup (#14232).
//!
//! Why: the user must read the same words in every tool, and "nothing holds
//! it" may be said only when everything was checked.
//! What: [`TextSearchReport::write_note`] builds `note` from the counts, by
//! section 5.1 of the hybrid recall design.
//! Test: `the_note_says_what_was_found`,
//! `nothing_found_is_said_only_when_everything_was_checked`.

use serde_json::Value;

use super::report::TextSearchReason::{LiteralSkipped, PalaceNotSearched};
use super::report::{LiteralCount, Searched, TextSearchReport, TextSearchState};

const NOT_FINISHED: &str = "The search for exact matches did not finish.";
/// Every store asked for is empty and none failed (#14232).
const NOTHING_TO_SEARCH: &str = "There was nothing to search.";
const NOT_SURE: &str = "No match found, but some memories could not be checked.";
/// Skipped literals the note names; it counts the rest.
const MOST_NAMED: usize = 3;
const UNCHECKED: &str = "Some memories could not be checked.";

impl TextSearchReport {
    /// Rebuild `note` from the state and the counts.
    pub(super) fn write_note(&mut self) {
        let mut lines: Vec<String> = Vec::new();
        match self.state {
            TextSearchState::Failed => {
                // Any other reason is a failure, and stays one in the text.
                let nothing = self.searched == Searched::Nothing
                    && self.reasons.iter().all(|r| *r == PalaceNotSearched);
                let said = if nothing {
                    NOTHING_TO_SEARCH
                } else {
                    NOT_FINISHED
                };
                lines.push(said.to_string());
            }
            TextSearchState::Ok => {
                lines.extend(self.exact.iter().map(|c| self.checked_line(c)));
            }
            TextSearchState::Partial => {
                let found: Vec<String> = self.exact.iter().filter_map(found_line).collect();
                let missed = found.len() < self.exact.len();
                lines.extend(found);
                // A skipped literal is named below; it leaves no memory unread.
                let unread = self.reasons.iter().any(|r| *r != LiteralSkipped);
                if missed {
                    lines.push(NOT_SURE.to_string());
                } else if unread {
                    lines.push(UNCHECKED.to_string());
                }
            }
        }
        if !self.in_rulings.is_empty() {
            let named = self.in_rulings.join(", ");
            // #14232: trusty-assistants removes this sentence by its words and
            // its place (`ask/own_hits.rs`); change both together.
            lines.push(format!("A ruling in another store holds {named}."));
        }
        if !self.skipped.is_empty() {
            // A pasted log can hold hundreds; `skipped` has them all.
            let named = &self.skipped[..self.skipped.len().min(MOST_NAMED)];
            let more = match self.skipped.len() - named.len() {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            lines.push(format!("Not looked up: {}{more}.", named.join(", ")));
        }
        self.note = lines.join(" ");
    }

    /// The line of one literal when every drawer was checked.
    fn checked_line(&self, count: &LiteralCount) -> String {
        if let Some(line) = found_line(count) {
            return line;
        }
        let literal = &count.literal;
        match count.superseded {
            Some(1) => return format!("The only memory that holds {literal} was replaced."),
            Some(n) if n > 1 => {
                return format!("All {n} memories that hold {literal} were replaced.");
            }
            _ => {}
        }
        let place = match self.searched {
            Searched::Store => "in this store".to_string(),
            Searched::Room => "in this room".to_string(),
            Searched::Wing => "in this wing".to_string(),
            Searched::Nothing => "in any store".to_string(),
            Searched::Stores(1) => "in the 1 store searched".to_string(),
            Searched::Stores(n) => format!("in the {n} stores searched"),
        };
        // #14232: only what the search looked at; expired memories and the
        // `prompts` room are not searched, and either can hold it.
        let none = format!("The search found no memory {place} that holds {literal}.");
        let number = literal.trim_start_matches('#');
        match count.plain {
            Some(1) => format!("{none} 1 holds the plain number {number}."),
            Some(n) if n > 1 => format!("{none} {n} hold the plain number {number}."),
            _ => none,
        }
    }
}

/// "3 shown of 3 that hold #5290.", when any live drawer holds it.
fn found_line(count: &LiteralCount) -> Option<String> {
    let found = count.found.filter(|n| *n > 0)?;
    Some(shown_line(&count.literal, count.shown, found))
}

fn shown_line(literal: &str, shown: usize, found: usize) -> String {
    let verb = if found == 1 { "holds" } else { "hold" };
    format!("{shown} shown of {found} that {verb} {literal}.")
}

/// Lower `shown` in a `text_search` field that is JSON already.
///
/// Why: the size cap drops rows after the answer is built, and `shown` and
/// `note` must follow it.
/// What: `shown` gives the count of a literal; the sentence of that literal in
/// `note` is written again.
/// Test: `a_later_cut_rewrites_the_count_and_the_note`.
#[cfg_attr(not(feature = "server"), allow(dead_code))]
pub(crate) fn recount_shown(text_search: &mut Value, shown: impl Fn(&str) -> usize) {
    let mut note = text_search["note"].as_str().unwrap_or_default().to_string();
    let exact = text_search.get_mut("exact").and_then(Value::as_array_mut);
    for count in exact.into_iter().flatten() {
        let Some(literal) = count["literal"].as_str().map(str::to_string) else {
            continue;
        };
        let (before, now) = (count["shown"].as_u64().unwrap_or(0), shown(&literal));
        if let Some(found) = count["found"].as_u64() {
            let old = shown_line(&literal, before as usize, found as usize);
            note = note.replacen(&old, &shown_line(&literal, now, found as usize), 1);
        }
        count["shown"] = now.into();
    }
    if let Some(field) = text_search.get_mut("note") {
        *field = note.into();
    }
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod report_tests;
