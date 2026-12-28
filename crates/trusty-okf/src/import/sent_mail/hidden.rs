//! What a mail import does with the hidden mails and people of a tree. #14537
//!
//! Why: an entry with `source_status: deleted` is hidden from every reader,
//! but it still holds its ID, its mail ID and its address. An import that
//! does not know it asks for the mail again, or makes a second entry.
//! What:
//! - A hidden mail stays hidden: it is not read again, it names nobody and it
//!   counts for nobody.
//! - A hidden person comes back under the same ID when a new mail names them,
//!   by the rule of `why_hidden`. Any other hidden person stays hidden, is
//!   counted, and no new mail links to them.
//! - A visible person whom a hidden mail names gets the count and the days of
//!   the visible mails at the start of each run. Nobody is hidden for having
//!   no visible mail left; they are counted.
//! - Who comes back keeps the ID, the text and every key an import does not
//!   own, also when the file was changed outside an import: the hide itself
//!   is such a change.
//!
//! Test: `a_hidden_mail_stays_hidden_and_names_nobody`,
//! `a_hidden_person_comes_back_with_a_new_mail_under_one_id`,
//! `a_person_hidden_for_another_reason_stays_hidden`,
//! `a_count_goes_down_to_the_visible_mails_without_a_new_one`.

use std::collections::BTreeSet;

use serde_yaml::Value;

use super::entry::{count_line, hex, mail_of, strings_of, text};
use super::names::unquote;
use super::{BY_HAND, Change, SentMailImport};
use crate::OkfError;
use crate::bundle::tree::{SkipReason, Tree, TreeEntry};
use crate::format::concept::{Concept, link_values, parse_concept};
use crate::format::hash::bytes_hash;
use crate::format::id::ConceptId;

/// The mail is in the tree and hidden.
pub(super) const MAIL: &str = "hidden in the tree";
/// The person is hidden, and not because their mails are.
const PERSON: &str = "hidden for another reason than a hidden mail";
/// A damaged mail is never taken for a missing one.
const DOUBT: &str = "a mail that cannot be read could name them";
/// No visible mail links to the person.
pub(super) const NO_MAIL: &str = "no visible mail names them";

/// The keys that hide an entry; the second one says since when.
const MARKS: [&str; 2] = ["source_status", "tombstoned"];

/// An entry as it is, `None` when it is new, or why it is left.
type Found = Result<Option<Concept>, &'static str>;

/// Take the marks off, so readers see the entry again.
pub(super) fn show(c: &mut Concept) {
    for key in MARKS {
        c.remove(key);
    }
}

/// Why the hidden person `e` stays hidden when a new mail names them; `None`
/// when they come back. The one place of this rule.
///
/// Why: the mark has no reason in it, so the links must tell: a hidden mail
/// names the person and no visible one does.
/// Owner's answer: "a new mail may bring back" keeps this; "a removal on
/// purpose stays" adds a check of its own mark on `e` here, before the rest.
/// Test: `a_person_hidden_for_another_reason_stays_hidden`,
/// `a_mail_that_cannot_be_read_keeps_a_person_hidden`.
fn why_hidden(
    e: &TreeEntry,
    by_hidden: &BTreeSet<String>,
    by_visible: &BTreeSet<&str>,
    doubt: bool,
) -> Option<&'static str> {
    let id = e.id.as_str();
    if !by_hidden.contains(id) || by_visible.contains(id) {
        return Some(PERSON);
    }
    doubt.then_some(DOUBT)
}

/// Whether the tree has a mail that cannot be read, or a path without an ID
/// that could hold one, as a folder that cannot be listed.
fn in_doubt(tree: &Tree) -> bool {
    let unread = [
        SkipReason::Damaged,
        SkipReason::TooLarge,
        SkipReason::Unreadable,
    ];
    let count = |r: &SkipReason| tree.skipped.get(r).copied().unwrap_or_default();
    unread.iter().map(count).sum::<usize>() > tree.unread.len()
        || tree.unread.iter().any(|id| mail_of(id).is_some())
}

impl SentMailImport {
    /// Learn the hidden mails and people, after the visible ones; returns
    /// whom the hidden mails name.
    ///
    /// What: a visible or an unreadable entry for the same mail or address
    /// goes before a hidden one. Among hidden ones who can come back goes
    /// first; then the address in the item ID, a listed one, one in quotes.
    /// Test: `a_hidden_person_comes_back_with_a_new_mail_under_one_id`,
    /// `a_damaged_person_file_is_not_taken_for_a_missing_one`,
    /// `of_two_hidden_entries_the_one_that_can_comes_back`.
    pub(super) fn index_hidden(&mut self, tree: &Tree) -> BTreeSet<String> {
        let mut named = BTreeSet::new();
        for e in &tree.hidden {
            if let Some(mail) = mail_of(e.id.as_str()) {
                if !self.mails.contains_key(mail) {
                    self.hidden_mails.insert(mail.to_string());
                }
                let to = e.entity.frontmatter.get("sent_to").map(link_values);
                named.extend(to.unwrap_or_default());
            }
        }
        // The links are those of the visible mails only at this point.
        let links = self.links.values().flat_map(|(_, to)| to);
        let visible: BTreeSet<&str> = links.map(String::as_str).collect();
        let doubt = in_doubt(tree);
        let (mut addresses, mut hashes) = (Vec::new(), Vec::new());
        for e in &tree.hidden {
            let id = e.id.as_str();
            let Some(name) = id.strip_prefix("people/") else {
                continue;
            };
            let why = why_hidden(e, &named, &visible, doubt);
            self.hidden_people.insert(id.to_string(), why);
            let stays = why.is_some();
            let item = e.entity.get_str("source_item_id");
            if let Some(address) = item.and_then(|i| i.strip_prefix("to:")) {
                addresses.push((stays, 0, address.to_lowercase(), id));
            } else if let Some((_, hash)) = name.rsplit_once('-') {
                hashes.push((stays, hash, id));
            }
            for address in strings_of(e.entity.frontmatter.get("addresses")) {
                addresses.push((stays, 1, address.to_lowercase(), id));
                addresses.push((stays, 2, unquote(&address).to_lowercase(), id));
            }
        }
        addresses.sort();
        for (_, _, address, id) in addresses {
            // An entry known only by its hash holds the address already.
            if !self.by_hash.contains_key(&hex(&address)[..8]) {
                self.people.entry(address).or_insert_with(|| id.to_string());
            }
        }
        hashes.sort();
        for (_, hash, id) in hashes {
            let of = self.by_hash.entry(hash.to_string());
            of.or_insert_with(|| id.to_string());
        }
        named
    }

    /// Give each visible person of `named` the count of their visible mails.
    ///
    /// Why: a mail can be hidden without a recount, and no new mail may ever
    /// name its people again.
    /// What: runs before any mail is asked for, so only mails in the tree
    /// count; a new mail then raises the count as ever. A right count is not
    /// touched. A person without a visible mail, and a wrong count in a file
    /// no import owns or beside a mail that cannot be read, are left and
    /// counted.
    ///
    /// # Errors
    /// A read or write failure; the run then does not start, and the next
    /// one goes on.
    /// Test: `a_count_goes_down_to_the_visible_mails_without_a_new_one`,
    /// `a_wrong_count_in_a_file_not_owned_is_left_and_reported`,
    /// `a_stop_during_a_recount_leaves_the_old_count_or_the_new_one`.
    pub(super) fn recount(
        &mut self,
        named: &BTreeSet<String>,
        tree: &Tree,
    ) -> Result<(), OkfError> {
        let doubt = in_doubt(tree);
        let sent = self.sent_to(named.iter());
        for (id, s) in &sent {
            if !id.starts_with("people/") || self.hidden_people.contains_key(id) {
                continue;
            }
            // A link can hold anything, also what is no ID or has no file.
            let Ok(cid) = ConceptId::parse(id) else {
                continue;
            };
            let Some(bytes) = self.bytes(&cid)? else {
                continue;
            };
            let standing = self.standing(id, &bytes_hash(&bytes));
            let Ok((old, _)) = parse_concept(cid.clone(), &String::from_utf8_lossy(&bytes)) else {
                let why = standing.err().unwrap_or(BY_HAND);
                self.seen.insert(id.clone(), Change::Left(why));
                continue;
            };
            let mut next = old.clone();
            if s.count > 0 {
                next.set("source_timestamp", text(&s.last));
                count_line(&mut next, s);
                if next.values() == old.values() && next.body == old.body {
                    continue;
                }
            }
            let change = match standing {
                _ if s.count == 0 => Change::Left(if doubt { DOUBT } else { NO_MAIL }),
                Err(why) => Change::Left(why),
                Ok(()) if doubt => Change::Left(DOUBT),
                Ok(()) => self.save(&cid, next, Some(&old))?,
            };
            self.seen.insert(id.clone(), change);
        }
        Ok(())
    }

    /// Why the hidden person `id` stays hidden; `None` for everybody else.
    ///
    /// Test: `a_person_hidden_for_another_reason_stays_hidden`.
    pub(super) fn stays_hidden(&self, id: &str) -> Option<&'static str> {
        self.hidden_people.get(id).copied().flatten()
    }

    /// The entry of the person `id` to write, and whether they come back.
    ///
    /// What: a hidden person who comes back is taken as they are. For
    /// everybody else, and for a file that is not hidden or not readable any
    /// more, the ownership rules decide.
    /// Test: `a_hidden_person_comes_back_with_a_new_mail_under_one_id`.
    pub(super) fn find(&self, id: &ConceptId, item: &str) -> Result<(Found, bool), OkfError> {
        match self.hidden_people.get(id.as_str()) {
            Some(Some(why)) => return Ok((Err(*why), false)),
            Some(None) => {
                let text = self.bytes(id)?.and_then(|b| String::from_utf8(b).ok());
                let entry = text.and_then(|t| parse_concept(id.clone(), &t).ok());
                let hidden = |c: &Concept| {
                    let status = c.get("source_status").and_then(Value::as_str);
                    status == Some("deleted")
                };
                if let Some(c) = entry.map(|(c, _)| c).filter(hidden) {
                    return Ok((Ok(Some(c)), true));
                }
            }
            None => {}
        }
        Ok((self.load(id, item)?, false))
    }
}
