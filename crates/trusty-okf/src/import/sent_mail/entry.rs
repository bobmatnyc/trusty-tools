//! The form of one mail entry and one person entry, without any file access.
//! #14391
//!
//! Why: apart from the writer, so the form that live trees already hold reads
//! in one place.
//! What: [`person`] and [`message`] set the keys and the text an import owns
//! on a concept and leave every other key as it is; the rest are the small
//! rules under them: [`slug`], [`day_of`], [`mail_of`] and the list keys.
//! Test: `super::tests` (`sent_mail_tests.rs`).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_yaml::{Mapping, Value};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use super::SentMail;
use super::names::{is_named, is_role, unquote};
use crate::format::concept::Concept;
use crate::format::id::ConceptId;

/// How the first line of a person's text starts.
const SENT_LINE: &str = "Mails sent to this address:";
/// The type of an entry for a person, and for a mailbox of a role.
const PERSON: &str = "Person";
const MAILBOX: &str = "Mailbox";
/// The key that says `unknown` while the title is only an address.
const NAME_STATUS: &str = "name_status";
/// The longest slug, in characters.
const SLUG: usize = 60;

/// One person as the mails of one slice name them: name to how often.
#[derive(Default)]
pub(in crate::import) struct Named {
    pub names: BTreeMap<String, usize>,
}

impl Named {
    /// The most frequent name, the first in the alphabet on a tie, else the
    /// address.
    pub fn title<'a>(&'a self, address: &'a str) -> &'a str {
        self.names
            .iter()
            .max_by(|(a, m), (b, n)| m.cmp(n).then(b.cmp(a)))
            .map_or(address, |(name, _)| name.as_str())
    }
}

/// The mails that link to one person: how many, first and last day.
#[derive(Default)]
pub(super) struct Sent {
    pub count: usize,
    pub first: String,
    pub last: String,
}

/// `old`, or a new concept `id` of the type `kind`.
pub(in crate::import) fn start(old: Option<&Concept>, id: &ConceptId, kind: &str) -> Concept {
    old.cloned().unwrap_or_else(|| {
        let mut c = Concept::new(id.clone(), Mapping::new(), String::new());
        c.set("type", text(kind));
        c
    })
}

/// Set what a mail import knows of the person at `address`.
///
/// What: [`identify`], and the count line above the rest of the text.
/// Test: `july_entries_are_taken_over_in_place`,
/// `people_carry_names_aliases_and_counts`.
pub(super) fn person(c: &mut Concept, address: &str, who: &Named, sent: &Sent) {
    identify(c, &[address], who);
    count_line(c, sent);
}

/// Set the count line above the rest of the text.
///
/// Test: `a_count_goes_down_to_the_visible_mails_without_a_new_one`.
pub(super) fn count_line(c: &mut Concept, sent: &Sent) {
    let Sent { count, first, last } = sent;
    let head = format!("{SENT_LINE} {count}, from {first} to {last}.");
    c.body = with_head(&c.body, &head);
}

/// Set the names and addresses an import knows of one person. #14462: the
/// contact import uses it too, so both keep one rule for a name.
///
/// What: an existing person keeps the title and every key not named here
/// (organizations, mentions, sources). Aliases and addresses only grow. A
/// title that is still only an address gives way to the first
/// name seen, and the mark for "no name" goes. #14461: whether the entry is a
/// person or a role mailbox follows from its title and addresses each time,
/// so it does not depend on the order of the mails.
/// Test: `july_entries_are_taken_over_in_place`,
/// `a_role_mailbox_and_an_unknown_name_are_marked`,
/// `an_entry_with_a_quoted_address_gets_no_second_one`,
/// `a_name_fills_an_unknown_one_and_replaces_no_other`.
pub(in crate::import) fn identify(c: &mut Concept, known: &[&str], who: &Named) {
    let address = known.first().copied().unwrap_or_default();
    let title = match c.get("title").and_then(Value::as_str) {
        Some(t) if !t.is_empty() && (is_named(t) || who.names.is_empty()) => t.to_string(),
        _ => who.title(address).to_string(),
    };
    let mut aliases = strings(c, "aliases");
    aliases.extend(who.names.keys().cloned());
    aliases.remove(&title);
    let mut addresses = strings(c, "addresses");
    for address in known {
        let same = |a: &String| unquote(a).eq_ignore_ascii_case(address);
        if !addresses.iter().any(same) {
            addresses.insert(address.to_string());
        }
    }
    c.set("title", text(&title));
    let kind = c.get("type").and_then(Value::as_str);
    if matches!(kind, Some(PERSON | MAILBOX)) {
        let role = is_role(&title, addresses.iter().map(String::as_str));
        c.set("type", text(if role { MAILBOX } else { PERSON }));
    }
    if is_named(&title) {
        c.remove(NAME_STATUS);
    } else {
        c.set(NAME_STATUS, text("unknown"));
    }
    set_list(c, "aliases", aliases);
    set_list(c, "addresses", addresses);
}

/// Set the subject, the text and the links to the people of one mail.
///
/// Test: `people_carry_names_aliases_and_counts`.
pub(super) fn message(c: &mut Concept, mail: &SentMail, to: &BTreeSet<String>) {
    let or = |s: &str, none: &str| if s.is_empty() { none } else { s }.to_string();
    let subject = mail.subject.split_whitespace().collect::<Vec<_>>();
    c.set("title", text(&or(&subject.join(" "), "(no subject)")));
    let links = to.iter().map(|p| format!("[[{p}]]")).collect();
    set_list(c, "sent_to", links);
    c.body = format!("\n{}\n", or(mail.text.trim(), "(no own text)"));
}

/// The mail ID in a `mail/<month>/<mail ID>` concept ID.
pub(super) fn mail_of(id: &str) -> Option<&str> {
    id.strip_prefix("mail/")?.rsplit_once('/').map(|(_, m)| m)
}

/// The item ID of the person at `address`.
pub(super) fn person_item(address: &str) -> String {
    format!("to:{address}")
}

/// `at` to the second, as an entry writes it.
pub(in crate::import) fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The day of a timestamp: its first ten characters.
pub(super) fn day_of(at: &str) -> String {
    at.chars().take(10).collect()
}

pub(in crate::import) fn text(s: &str) -> Value {
    Value::String(s.to_string())
}

/// The strings of a key that holds one string or a list of them.
pub(in crate::import) fn strings(c: &Concept, key: &str) -> BTreeSet<String> {
    strings_of(c.get(key))
}

/// The strings of one value: itself, or those of a list.
pub(in crate::import) fn strings_of(value: Option<&Value>) -> BTreeSet<String> {
    match value {
        Some(Value::Sequence(all)) => all
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        Some(Value::String(one)) => BTreeSet::from([one.clone()]),
        _ => BTreeSet::new(),
    }
}

/// Set a list key, or remove it when the list is empty.
fn set_list(c: &mut Concept, key: &str, all: BTreeSet<String>) {
    if all.is_empty() {
        c.remove(key);
    } else {
        let all = all.into_iter().map(Value::String).collect();
        c.set(key, Value::Sequence(all));
    }
}

/// `body` with `head` in place of its count line, or above it when it has
/// none; the rest stays byte for byte.
fn with_head(body: &str, head: &str) -> String {
    let rest = body.trim_start_matches('\n');
    if !rest.starts_with(SENT_LINE) {
        let gap = if rest.is_empty() { "\n" } else { "\n\n" };
        return format!("\n{head}{gap}{rest}");
    }
    let rest = rest.find('\n').map_or("\n", |at| &rest[at..]);
    format!("\n{head}{rest}")
}

/// The SHA-256 of `s` in hex.
pub(in crate::import) fn hex(s: &str) -> String {
    let digest = Sha256::digest(s.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The file-name form of a person's name: plain letters and digits, at most
/// [`SLUG`] characters, `x` when nothing is left.
///
/// Test: `ids_are_the_ones_of_the_first_import`.
pub(in crate::import) fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.nfkd().filter(char::is_ascii) {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(SLUG);
    match out.trim_matches('-') {
        "" => "x".to_string(),
        s => s.to_string(),
    }
}
