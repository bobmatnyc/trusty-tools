//! The sentence every surface prints about the exact lookup (#14232).
//!
//! Why: the user must read the same words in every tool, and "nothing holds
//! it" may be said only when everything was checked.
//! What: [`TextSearchReport::write_note`] builds `note` from the counts, by
//! section 5.1 of the hybrid recall design.
//! Test: `the_note_says_what_was_found`,
//! `nothing_found_is_said_only_when_everything_was_checked`.

use super::report::TextSearchReason::LiteralSkipped;
use super::report::{LiteralCount, Searched, TextSearchReport, TextSearchState};

const NOT_FINISHED: &str = "The search for exact matches did not finish.";
const NOT_SURE: &str = "No match found, but some memories could not be checked.";
const UNCHECKED: &str = "Some memories could not be checked.";

impl TextSearchReport {
    /// Rebuild `note` from the state and the counts.
    pub(super) fn write_note(&mut self) {
        let mut lines: Vec<String> = Vec::new();
        match self.state {
            TextSearchState::Failed => lines.push(NOT_FINISHED.to_string()),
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
        if !self.skipped.is_empty() {
            lines.push(format!("Not looked up: {}.", self.skipped.join(", ")));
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
            Searched::Stores(1) => "in the 1 store searched".to_string(),
            Searched::Stores(n) => format!("in the {n} stores searched"),
        };
        let none = format!("No memory {place} holds {literal}.");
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
    let literal = &count.literal;
    let verb = if found == 1 { "holds" } else { "hold" };
    Some(format!(
        "{} shown of {found} that {verb} {literal}.",
        count.shown
    ))
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod report_tests;
