//! Who holds an issue, from its comments in list order (#8250).
//!
//! Why: the rule's line 1 is "the newest valid claim, handoff or owner ruling",
//! and whether a line is valid depends on who held the issue when it was posted.
//! What: [`read`] walks the comments once. An owner ruling has no fixed line,
//! so it is not read; every answer says so.
//! Test: `owner_*` in `tests.rs`.

use super::lines::{Line, Scan, Who, scan};
use super::reads::Comment;

/// The doubt when the owner's id comes from an unexpected login.
const OTHER_LOGIN: &str = "a line in the owner's name, from another login than the one that \
                           posted the claim or handoff";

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
    /// Index of the comment that resembles an ownership line and is not one.
    pub(super) near: Option<usize>,
    /// Login that posted the holder's claim, or the handoff to the holder.
    by: Option<String>,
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
                ledger.near = Some(at);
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
        let applied = match line {
            Line::Claimed { who, confirmed } => ledger.claim(who, confirmed, login, &comment.body),
            Line::Withdrawn(who) => ledger.gives_up(&who, login).map(|ends| {
                if ends {
                    ledger.previous = ledger.holder.take();
                }
            }),
            Line::HandedOff { from, to } => ledger.gives_up(&from, login).map(|ends| {
                if ends {
                    ledger.previous = ledger.holder.take();
                    ledger.by = Some(login.to_string());
                    ledger.holder = Some(Holder {
                        name: to.name,
                        id: to.id,
                        login: None,
                    });
                }
            }),
        };
        if let Err(why) = applied {
            ledger.doubt = Some(format!("comment {}: {why}", at + 1));
            return ledger;
        }
    }
    ledger
}

impl Ledger {
    /// Apply one claim; the error is the doubt it raises.
    ///
    /// Test: `owner_two_sessions_on_one_login_are_told_apart_by_id_8250`,
    /// `owner_only_the_fixed_phrase_confirms_a_claim_8250`,
    /// `owner_after_a_handoff_another_login_makes_it_unclear_8250`.
    fn claim(
        &mut self,
        who: Who,
        confirmed: bool,
        login: &str,
        body: &str,
    ) -> Result<(), &'static str> {
        let claimed = Holder {
            name: who.name,
            id: who.id,
            login: Some(login.to_string()),
        };
        let Some(holder) = &self.holder else {
            self.holder = Some(claimed);
            self.by = Some(login.to_string());
            return Ok(());
        };
        let same_login = self.by.as_deref().is_some_and(|l| same(l, login));
        let same_name = holder.name == claimed.name;
        let same_session = match (&holder.id, &claimed.id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => same_name,
            _ => false,
        };
        if same_login && same_session {
            self.holder = Some(claimed);
            return Ok(());
        }
        if same_session && holder.login.is_none() {
            return Err(OTHER_LOGIN);
        }
        // The confirmation the rule asks for: the same name and login, now with
        // the id, in a claim whose text starts with the fixed phrase.
        let replaces = holder.login.is_some() && same_login && same_name && claimed.id.is_some();
        if confirmed && replaces {
            self.previous = self.holder.replace(claimed);
            return Ok(());
        }
        if says(body, "stale") && says(body, "claim") {
            return Err(
                "a claim that says it replaces a stale claim; a program cannot check that \
                 the earlier session is gone",
            );
        }
        // Any other claim on a held issue is not valid and changes nothing.
        Ok(())
    }

    /// Whether `who`, writing as `login`, is the current owner giving up.
    ///
    /// Why: the short id is public, so any login can type it (#8250 D1).
    /// What: an error when the line names the owner and its login is not the
    /// one that posted the claim or handoff.
    /// Test: `owner_after_a_handoff_another_login_makes_it_unclear_8250`.
    fn gives_up(&self, who: &Who, login: &str) -> Result<bool, &'static str> {
        let Some(holder) = &self.holder else {
            return Ok(false);
        };
        let named = match &holder.id {
            Some(id) => who.id.as_ref() == Some(id),
            None => who.name == holder.name,
        };
        let same_login = self.by.as_deref().is_some_and(|l| same(l, login));
        if named && !same_login {
            return Err(OTHER_LOGIN);
        }
        Ok(named)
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
