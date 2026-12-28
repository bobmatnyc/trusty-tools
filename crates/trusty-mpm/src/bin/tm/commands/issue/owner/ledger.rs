//! Who holds an issue, from its comments in list order (#8250).
//!
//! Why: the rule's line 1 is "the newest valid claim, handoff or owner ruling",
//! and whether a line is valid depends on who held the issue when it was posted.
//! What: [`read`] walks the comments once. An owner ruling has no fixed line,
//! so it is not read; every answer says so.
//! Test: `owner_*` in `tests.rs`.

use super::lines::{Line, Scan, Who, scan};
use super::reads::Comment;

/// The session that holds the issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Holder {
    /// Session name.
    pub(crate) name: String,
    /// Short id, when the line carries one.
    pub(crate) id: Option<String>,
    /// Login that posted the claim; `None` after a handoff, which names none.
    pub(crate) login: Option<String>,
}

/// The result of one walk over the comments.
#[derive(Debug, Default)]
pub(super) struct Ledger {
    /// The current holder.
    pub(super) holder: Option<Holder>,
    /// The holder before that one.
    pub(super) previous: Option<Holder>,
    /// Why ownership cannot be decided, when a comment prevents it.
    pub(super) doubt: Option<String>,
}

/// Walk `comments` in list order.
///
/// Test: `owner_of_two_claims_the_earlier_wins_8250`,
/// `owner_handoff_moves_the_issue_8250`,
/// `owner_a_handoff_that_is_not_the_owners_changes_nothing_8250`,
/// `owner_an_unreadable_claim_line_is_unclear_8250`.
pub(super) fn read(comments: &[Comment]) -> Ledger {
    let mut ledger = Ledger::default();
    for (at, comment) in comments.iter().enumerate() {
        let line = match scan(&comment.body) {
            Scan::Nothing => continue,
            Scan::Fixed(line) => line,
            Scan::Near => {
                ledger.doubt = Some(format!(
                    "comment {} resembles a claim, withdrawal or handoff line and does not \
                     parse as one; its author can edit it to the fixed form",
                    at + 1
                ));
                return ledger;
            }
        };
        let Some(login) = comment.login.as_deref() else {
            ledger.doubt = Some(format!(
                "comment {} is an ownership line whose author's login is unreadable",
                at + 1
            ));
            return ledger;
        };
        match line {
            Line::Claimed(who) => {
                if let Some(why) = ledger.claim(who, login, &comment.body) {
                    ledger.doubt = Some(format!("comment {}: {why}", at + 1));
                    return ledger;
                }
            }
            Line::Withdrawn(who) => {
                if ledger.gives_up(&who, login) {
                    ledger.previous = ledger.holder.take();
                }
            }
            Line::HandedOff { from, to } => {
                if ledger.gives_up(&from, login) {
                    ledger.previous = ledger.holder.take();
                    ledger.holder = Some(Holder {
                        name: to.name,
                        id: to.id,
                        login: None,
                    });
                }
            }
        }
    }
    ledger
}

impl Ledger {
    /// Apply one claim; the answer is a doubt, when the claim raises one.
    fn claim(&mut self, who: Who, login: &str, body: &str) -> Option<&'static str> {
        let claimed = Holder {
            name: who.name,
            id: who.id,
            login: Some(login.to_string()),
        };
        let Some(holder) = &self.holder else {
            self.holder = Some(claimed);
            return None;
        };
        let same_login = holder.login.as_deref().is_none_or(|l| same(l, login));
        let same_name = holder.name == claimed.name;
        let same_session = match (&holder.id, &claimed.id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => same_name,
            _ => false,
        };
        if same_login && same_session {
            self.holder = Some(claimed);
            return None;
        }
        // The confirmation the rule asks for: the same name and login, now with
        // the id, in a claim that says who confirmed it.
        let confirmed = holder.login.is_some() && same_login && same_name && claimed.id.is_some();
        if confirmed && says(body, "confirmed") {
            self.previous = self.holder.replace(claimed);
            return None;
        }
        if says(body, "stale") && says(body, "claim") {
            return Some(
                "a claim that says it replaces a stale claim; a program cannot check that \
                 the earlier session is gone",
            );
        }
        // Any other claim on a held issue is not valid and changes nothing.
        None
    }

    /// Whether `who`, writing as `login`, is the current owner giving up.
    fn gives_up(&self, who: &Who, login: &str) -> bool {
        let Some(holder) = &self.holder else {
            return false;
        };
        let named = match &holder.id {
            Some(id) => who.id.as_ref() == Some(id),
            None => who.name == holder.name,
        };
        named && holder.login.as_deref().is_none_or(|l| same(l, login))
    }
}

/// Whether two GitHub logins are one account; logins ignore case.
pub(super) fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Whether `body` contains `word` as a whole word.
fn says(body: &str, word: &str) -> bool {
    body.split(|c: char| !c.is_alphanumeric())
        .any(|w| w.eq_ignore_ascii_case(word))
}
