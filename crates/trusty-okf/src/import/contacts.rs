//! The cards of an address book, added to the people of one bundle. #14462
//!
//! Why: mails name many people only by an address; an address book knows the
//! names. A card must never land on the wrong person, and the same list again
//! must change nothing.
//! What: [`ContactImport`] over the document writer (undo lists, ledger,
//! ownership) and the person rules of the mail import ([`identify`]).
//! [`ContactImport::plan`] compares the whole list with the tree and writes
//! nothing; [`ContactImport::apply`] writes a plan.
//! - Match: the person who holds this card from an earlier run, an exact
//!   address, or an exact number; never a name. A card for two people and a
//!   person for several cards are left alone. A number that two cards of the
//!   list share does not make them one person; an address that two cards
//!   share leaves the card without a person alone.
//! - Source: a card stands as a whole under [`CARDS`], with its source and
//!   its ID. Title, aliases and addresses follow the rules of the mail import.
//! - Ownership: an entry changed or removed by hand is left alone.
//! - A card that is gone from the list is counted; nothing is deleted.
//!
//! No error or count holds a name, an address or a number.
//! Test: `contacts_tests.rs` beside this file.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, FixedOffset};
use serde_yaml::{Mapping, Value};

use super::documents::{DocumentImport, Undone, parse};
use super::sent_mail::entry::{Named, hex, identify, slug, start, strings, strings_of, text};
use super::sent_mail::names::{is_address, is_named, unquote};
use super::sent_mail::{BY_HAND, REMOVED};
use crate::OkfError;
use crate::build::ledger::{ItemStatus, LedgerRecord};
use crate::build::registry::SourceSpec;
use crate::build::trust::{TRUST_KEY, TrustLabel};
use crate::bundle::ops::failpoint;
use crate::bundle::record::instant_string;
use crate::format::concept::{Concept, render_concept};
use crate::format::hash::bytes_hash;
use crate::format::id::ConceptId;
use crate::format::raw::render_entry;

/// The first word of a run's name.
const RUN: &str = "contacts";
/// The key of a person that holds the cards, one per source.
pub const CARDS: &str = "contact_cards";
/// The fewest digits of a number that can say who somebody is.
const MIN_DIGITS: usize = 7;

/// The card fits two people of the tree.
pub const TWO_PEOPLE: &str = "two people for one contact";
/// The person already has another card, or two cards hold one address.
pub const SEVERAL_CARDS: &str = "several contacts for one person";
/// Nothing on the card can say who it is.
pub const NO_KEY: &str = "no address or number";
/// Nobody in the tree fits, and the card names no person.
pub const NO_NAME: &str = "no name";

/// One card, cleaned by the caller: no line ends or control characters. It
/// has no `Debug`, so that no message can print one.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Contact {
    /// Its ID in the address book; each once in a list.
    pub id: String,
    /// The person's name; may be empty.
    pub name: String,
    /// Mail addresses as they stand on the card.
    pub addresses: Vec<String>,
    /// Phone numbers as they stand on the card.
    pub phones: Vec<String>,
    /// May be empty.
    pub organization: String,
    /// The job title; may be empty.
    pub title: String,
}

/// What a plan would do or a run did: numbers only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactCounts {
    /// People that did not exist.
    pub new: usize,
    /// People that existed and change.
    pub changed: usize,
    /// People that are already as they should be.
    pub unchanged: usize,
    /// Among the changed: those that had no name and get one.
    pub named: usize,
    /// Cards left alone, by reason.
    pub left: BTreeMap<&'static str, usize>,
    /// Addresses and numbers on the cards that are none.
    pub values_left: usize,
    /// Cards of an earlier run that the list does not hold any more.
    pub gone: usize,
}

impl ContactCounts {
    fn leave(&mut self, why: &'static str) {
        *self.left.entry(why).or_default() += 1;
    }
}

/// One card's person: what stands there and what will.
struct Step {
    item: String,
    id: ConceptId,
    before: Option<Vec<u8>>,
    next: Concept,
    /// Whether an unknown name gets known.
    named: bool,
}

/// What one list of cards changes in the tree as it is now.
pub struct ContactPlan {
    steps: Vec<Step>,
    /// The numbers to show before anything is written.
    pub counts: ContactCounts,
    /// Stands for this list and this tree: an equal seal means equal changes.
    pub seal: String,
}

impl ContactPlan {
    /// Whether there is nothing to write.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// One person of the tree.
struct Person {
    id: String,
    bytes: Vec<u8>,
    entry: Concept,
    /// Their card of this source.
    card: Option<Mapping>,
    /// What an address or a number must equal to mean them.
    keys: BTreeSet<String>,
}

impl Person {
    /// The ID of their card.
    fn item(&self) -> Option<&str> {
        self.card.as_ref()?.get("item")?.as_str()
    }
}

/// One card with its values in the form that is compared and kept.
struct Card<'a> {
    contact: &'a Contact,
    addresses: BTreeSet<String>,
    phones: BTreeSet<String>,
    keys: BTreeSet<String>,
}

/// The person a card joins, by position; `None` for a new one. `Err` is why
/// the card is left.
type Fit = Result<Option<usize>, &'static str>;

/// One import of cards into one bundle. See the module doc.
pub struct ContactImport {
    inner: DocumentImport,
}

impl ContactImport {
    /// Open the bundle in the folder `folder` of `parent` for one run. With
    /// `dry` nothing is written, no lock file either.
    ///
    /// # Errors
    /// As [`DocumentImport::open`].
    pub fn open(
        parent: &Path,
        folder: &str,
        store: SourceSpec,
        dry: bool,
        now: DateTime<FixedOffset>,
    ) -> Result<ContactImport, OkfError> {
        let inner = DocumentImport::open_as(RUN, parent, folder, store, dry, now)?;
        Ok(ContactImport { inner })
    }

    /// What `contacts`, the whole address book, changes. Writes nothing.
    ///
    /// # Errors
    /// A read failure in the bundle.
    /// Test: `only_an_exact_address_or_number_joins_a_person`,
    /// `the_same_list_again_changes_nothing`,
    /// `one_card_for_two_people_is_left_and_counted`.
    pub fn plan(&self, contacts: &[Contact]) -> Result<ContactPlan, OkfError> {
        let people = self.people()?;
        let mut counts = ContactCounts::default();
        let cards: Vec<Card<'_>> = contacts
            .iter()
            .map(|c| Card::of(c, &mut counts.values_left))
            .collect();
        let mut steps = Vec::new();
        let mut joined = HashSet::new();
        for (card, fit) in cards.iter().zip(self.fit(&people, &cards)) {
            let person = match fit {
                Ok(at) => at.map(|at| &people[at]),
                Err(why) => {
                    counts.leave(why);
                    continue;
                }
            };
            if let Some(p) = person {
                joined.insert(p.id.as_str());
                if let Err(why) = self.inner.standing(&p.id, &bytes_hash(&p.bytes)) {
                    counts.leave(why);
                    continue;
                }
            }
            let id = match person {
                Some(p) => p.id.clone(),
                None => self.new_id(card)?,
            };
            let id = ConceptId::parse(&id)?;
            let old = person.map(|p| &p.entry);
            let next = self.entry(&id, card, old);
            if old.is_some_and(|o| o.values() == next.values()) {
                counts.unchanged += 1;
                continue;
            }
            let named = old.is_some_and(|o| !has_name(o)) && has_name(&next);
            match person {
                Some(_) => counts.changed += 1,
                None => counts.new += 1,
            }
            counts.named += usize::from(named);
            steps.push(Step {
                item: card.contact.id.clone(),
                id,
                before: person.map(|p| p.bytes.clone()),
                next,
                named,
            });
        }
        let listed: HashSet<&str> = contacts.iter().map(|c| c.id.as_str()).collect();
        let missing = |p: &&Person| {
            p.item().is_some_and(|c| !listed.contains(c)) && !joined.contains(p.id.as_str())
        };
        counts.gone = people.iter().filter(missing).count();
        let mut seal = format!("{}\n{counts:?}\n", self.inner.store.id);
        for s in &steps {
            let before = s.before.as_deref().map(bytes_hash).unwrap_or_default();
            let next = hex(&render_concept(&s.next));
            seal.push_str(&format!("{}\n{before}\n{next}\n", s.id.as_str()));
        }
        Ok(ContactPlan {
            steps,
            counts,
            seal: hex(&seal),
        })
    }

    /// Write `plan`; returns its counts as they came out.
    ///
    /// What: the undo line, the person, then the ledger line, one card after
    /// the other. A person changed since the plan was made is left alone.
    ///
    /// # Errors
    /// Any write failure; the run must then end. The next plan goes on.
    /// Test: `a_contact_run_stopped_at_any_step_goes_on`,
    /// `an_edit_after_the_plan_is_left_alone`.
    pub fn apply(&mut self, plan: ContactPlan) -> Result<ContactCounts, OkfError> {
        let mut counts = plan.counts;
        for step in plan.steps {
            let id = step.id.as_str().to_string();
            if self.inner.bytes(&id)? != step.before {
                match step.before {
                    Some(_) => counts.changed -= 1,
                    None => counts.new -= 1,
                }
                counts.named -= usize::from(step.named);
                counts.leave(BY_HAND);
                continue;
            }
            if self.inner.out.is_none() {
                continue;
            }
            self.inner.register()?;
            let fingerprint = hex(&render_concept(&step.next));
            self.inner
                .write(&step.id, &step.item, step.before, step.next)?;
            failpoint("contact-ledger")?;
            self.inner.ledger.append(LedgerRecord {
                item_id: step.item,
                fingerprint,
                entity: id,
                ingested_at: instant_string(&self.inner.now),
                timestamp: None,
                status: ItemStatus::Ingested,
            })?;
        }
        Ok(counts)
    }

    /// The name of this run for [`Self::undo`]; `None` until it has written.
    pub fn run_name(&self) -> Option<&str> {
        self.inner.run_name()
    }

    /// The name of the newest run that wrote into this tree.
    ///
    /// # Errors
    /// A read failure in the bundle.
    pub fn last_run(&self) -> Result<Option<String>, OkfError> {
        self.inner.last_run(&format!("{RUN}-"))
    }

    /// Take back the run `run`, as [`DocumentImport::undo`] does; `None` for
    /// a name that is not of a contact run.
    ///
    /// # Errors
    /// As [`DocumentImport::undo`].
    /// Test: `an_undo_brings_every_person_back`.
    pub fn undo(&mut self, run: &str) -> Result<Option<Undone>, OkfError> {
        if !run.starts_with(&format!("{RUN}-")) {
            return Ok(None);
        }
        self.inner.undo(run)
    }

    /// End the run: write the `log.md` entries.
    ///
    /// # Errors
    /// As [`DocumentImport::finish`].
    pub fn finish(self) -> Result<(), OkfError> {
        self.inner.finish()
    }

    /// Every readable person of the tree, by ID.
    fn people(&self) -> Result<Vec<Person>, OkfError> {
        let ids = self.inner.taken.keys();
        let ids: BTreeSet<&String> = ids.filter(|id| id.starts_with("people/")).collect();
        let mut out = Vec::new();
        for id in ids {
            let Some(bytes) = self.inner.bytes(id)? else {
                continue;
            };
            // An unreadable file keeps its ID, and no card can fit it.
            let Ok(entry) = parse(&ConceptId::parse(id)?, &bytes) else {
                continue;
            };
            let mut keys: BTreeSet<String> = strings(&entry, "addresses")
                .iter()
                .filter_map(|a| address(a))
                .collect();
            let item = entry.get("source_item_id").and_then(Value::as_str);
            keys.extend(item.and_then(|i| i.strip_prefix("to:")).and_then(address));
            if keys.is_empty()
                && let Some((_, hash)) = id.rsplit_once('-')
            {
                // The ID of a person without an address is made of its hash.
                keys.insert(format!("#{hash}"));
            }
            let mut card = None;
            for c in cards_of(&entry) {
                keys.extend(strings_of(c.get("addresses")));
                let phones = strings_of(c.get("phones")).into_iter();
                keys.extend(phones.filter(|p| is_key(p)));
                if is_of(&c, &self.inner.store.id) {
                    card = Some(c);
                }
            }
            out.push(Person {
                id: id.clone(),
                bytes,
                entry,
                card,
                keys,
            });
        }
        Ok(out)
    }

    /// The person each card has from an earlier run. A card whose ID is new
    /// has the one whose card says the same: another Mac gives other IDs.
    ///
    /// Test: `the_same_cards_from_another_mac_change_nothing`.
    fn own(&self, people: &[Person], cards: &[Card<'_>]) -> Vec<Option<usize>> {
        let listed: HashSet<&str> = cards.iter().map(|c| c.contact.id.as_str()).collect();
        let (mut by_id, mut by_item) = (HashMap::new(), HashMap::new());
        let mut by_values = HashMap::new();
        for (at, p) in people.iter().enumerate() {
            by_id.insert(p.id.as_str(), at);
            if let (Some(item), Some(card)) = (p.item(), &p.card) {
                by_item.insert(item, at);
                if !listed.contains(item) {
                    by_values.insert(values_of(card), at);
                }
            }
        }
        let of = |c: &Card<'_>| {
            let item = c.contact.id.as_str();
            let written = || by_id.get(self.written_to(item)?).copied();
            let values = || values_of(&c.written(&self.inner.store.id, item));
            by_item
                .get(item)
                .copied()
                .or_else(written)
                .or_else(|| by_values.get(&values()).copied())
        };
        cards.iter().map(of).collect()
    }

    /// The entry an earlier run wrote the card `item` to; `None` after its
    /// undo.
    fn written_to(&self, item: &str) -> Option<&str> {
        let record = self.inner.ledger.get(item);
        let record = record.filter(|r| r.status == ItemStatus::Ingested)?;
        Some(&record.entity)
    }

    /// The hashes in the IDs of people another import wrote and somebody
    /// removed.
    ///
    /// Test: `a_person_removed_by_hand_does_not_come_back`.
    fn removed(&self) -> HashSet<&str> {
        let lines = self.inner.lines.iter();
        let gone = lines.filter(|(id, lines)| {
            let last = lines.last();
            !self.inner.taken.contains_key(*id) && !last.is_some_and(|l| l.run.starts_with(RUN))
        });
        gone.filter_map(|(id, _)| id.strip_prefix("people/")?.rsplit_once('-'))
            .map(|(_, hash)| hash)
            .collect()
    }

    /// Which person each card joins.
    ///
    /// Test: `a_number_two_cards_share_keeps_two_people`,
    /// `two_cards_for_one_person_are_left_and_counted`.
    fn fit(&self, people: &[Person], cards: &[Card<'_>]) -> Vec<Fit> {
        let mut by_key: HashMap<&str, BTreeSet<usize>> = HashMap::new();
        for (at, p) in people.iter().enumerate() {
            for key in &p.keys {
                by_key.entry(key).or_default().insert(at);
            }
        }
        let own = self.own(people, cards);
        let has = own.iter().enumerate();
        let owner: HashMap<usize, usize> = has.filter_map(|(n, at)| Some(((*at)?, n))).collect();
        let mut holders: HashMap<&str, usize> = HashMap::new();
        for address in cards.iter().flat_map(|c| &c.addresses) {
            *holders.entry(address).or_default() += 1;
        }
        let removed = self.removed();
        let mut asked: HashMap<usize, usize> = HashMap::new();
        let mut out: Vec<Fit> = Vec::new();
        for (n, card) in cards.iter().enumerate() {
            let hashes = card.addresses.iter().map(|a| format!("#{}", &hex(a)[..8]));
            let hashes: Vec<String> = hashes.collect();
            let mut hits: BTreeSet<usize> = own[n].into_iter().collect();
            for key in card.keys.iter().chain(&hashes) {
                for at in by_key.get(key.as_str()).into_iter().flatten() {
                    // Two cards of the list may share a number; each keeps
                    // its own person.
                    let other = owner.get(at).filter(|o| **o != n && !key.contains('@'));
                    if !other.is_some_and(|o| cards[*o].keys.contains(key)) {
                        hits.insert(*at);
                    }
                }
            }
            let mut hits = hits.into_iter();
            out.push(match (hits.next(), hits.next()) {
                (Some(_), Some(_)) => Err(TWO_PEOPLE),
                (Some(at), None) if owner.get(&at).is_some_and(|o| *o != n) => Err(SEVERAL_CARDS),
                (Some(at), None) => {
                    *asked.entry(at).or_default() += 1;
                    Ok(Some(at))
                }
                // The person this card had is gone.
                (None, _) if self.written_to(&card.contact.id).is_some() => Err(REMOVED),
                (None, _) if card.keys.is_empty() => Err(NO_KEY),
                (None, _) if card.addresses.iter().any(|a| holders[a.as_str()] > 1) => {
                    Err(SEVERAL_CARDS)
                }
                (None, _) if hashes.iter().any(|h| removed.contains(&h[1..])) => Err(REMOVED),
                (None, _) if !is_name(&card.contact.name) => Err(NO_NAME),
                (None, _) => Ok(None),
            });
        }
        for fit in &mut out {
            if let Ok(Some(at)) = fit
                && asked.get(at).is_some_and(|n| *n > 1)
            {
                *fit = Err(SEVERAL_CARDS);
            }
        }
        out
    }

    /// A concept ID for the person of a card that fits nobody: made of an
    /// address, as the mail import does, else of the card's ID. After an undo
    /// it is the same as before.
    fn new_id(&self, card: &Card<'_>) -> Result<String, OkfError> {
        let hash = hex(card.addresses.first().unwrap_or(&card.contact.id));
        let id = |n: usize| format!("people/{}-{}", slug(&card.contact.name), &hash[..n]);
        let short = id(8);
        let free = match self.inner.taken.get(&short) {
            Some(item) => *item == card.contact.id && self.inner.bytes(&short)?.is_none(),
            None => true,
        };
        Ok(if free { short } else { id(hash.len()) })
    }

    /// The person with this card: over `old`, every key this import does not
    /// own stays, and so does the text.
    ///
    /// Test: `a_name_fills_an_unknown_one_and_replaces_no_other`,
    /// `a_card_stands_with_its_source`.
    fn entry(&self, id: &ConceptId, card: &Card<'_>, old: Option<&Concept>) -> Concept {
        let store = &self.inner.store;
        let contact = card.contact;
        let mut c = start(old, id, "Person");
        if old.is_none() {
            c.set("source_id", text(&store.id));
            c.set("source_kind", text(store.kind()));
            c.set("source_item_id", text(&contact.id));
            let trust = TrustLabel::for_source(store);
            c.set(TRUST_KEY, text(trust.as_str()));
        }
        let mut who = Named::default();
        if is_name(&contact.name) {
            who.names.insert(contact.name.clone(), 1);
        }
        let known: Vec<&str> = card.addresses.iter().map(String::as_str).collect();
        identify(&mut c, &known, &who);
        let mut cards = cards_of(&c);
        let at = cards.iter().position(|m| is_of(m, &store.id));
        let next = card.written(&store.id, &contact.id);
        match at {
            // Another Mac can give the same card another ID: no change.
            Some(at) if values_of(&cards[at]) == values_of(&next) => {}
            Some(at) => cards[at] = next,
            None => cards.push(next),
        }
        let cards = cards.into_iter().map(Value::Mapping).collect();
        c.set(CARDS, Value::Sequence(cards));
        c
    }
}

impl<'a> Card<'a> {
    /// The card of `contact`; adds to `odd` the values that are no address or
    /// number.
    fn of(contact: &'a Contact, odd: &mut usize) -> Card<'a> {
        let mut kept = |values: &[String], form: fn(&str) -> Option<String>| {
            let good: Vec<String> = values.iter().filter_map(|v| form(v)).collect();
            *odd += values.len() - good.len();
            good.into_iter().collect::<BTreeSet<String>>()
        };
        let addresses = kept(&contact.addresses, address);
        let phones = kept(&contact.phones, phone);
        let numbers = phones.iter().filter(|p| is_key(p));
        Card {
            contact,
            keys: addresses.iter().chain(numbers).cloned().collect(),
            addresses,
            phones,
        }
    }

    /// The card as a person holds it.
    fn written(&self, source: &str, item: &str) -> Mapping {
        let mut m = Mapping::new();
        m.insert(text("source_id"), text(source));
        m.insert(text("item"), text(item));
        for (key, value) in [
            ("name", &self.contact.name),
            ("organization", &self.contact.organization),
            ("job_title", &self.contact.title),
        ] {
            if !value.is_empty() {
                m.insert(text(key), text(value));
            }
        }
        for (key, all) in [("addresses", &self.addresses), ("phones", &self.phones)] {
            if !all.is_empty() {
                let all = all.iter().map(|v| text(v)).collect();
                m.insert(text(key), Value::Sequence(all));
            }
        }
        m
    }
}

/// The cards a person holds.
fn cards_of(c: &Concept) -> Vec<Mapping> {
    let all = c.get(CARDS).and_then(Value::as_sequence);
    let all = all.into_iter().flatten();
    all.filter_map(Value::as_mapping).cloned().collect()
}

/// Whether the card is from the source `source`.
fn is_of(card: &Mapping, source: &str) -> bool {
    card.get("source_id").and_then(Value::as_str) == Some(source)
}

/// A card without its ID, as text to compare.
fn values_of(card: &Mapping) -> String {
    let mut card = card.clone();
    card.remove("item");
    render_entry(CARDS, &Value::Mapping(card))
}

fn is_name(s: &str) -> bool {
    !s.is_empty() && is_named(s)
}

fn has_name(c: &Concept) -> bool {
    c.get("title").and_then(Value::as_str).is_some_and(is_name)
}

/// `raw` as the mail import writes an address; `None` when it is none.
fn address(raw: &str) -> Option<String> {
    let address = unquote(raw).to_lowercase();
    is_address(&address).then_some(address)
}

/// `raw` as its digits, with a `+` before a country code; `None` when it is
/// no number.
///
/// What: spaces and the usual marks go, `00` at the start is `+`, and the
/// `(0)` after a country code goes. No country code is guessed.
/// Test: `numbers_are_compared_by_their_digits`.
fn phone(raw: &str) -> Option<String> {
    let mark = |c: char| {
        c.is_whitespace()
            || "-./".contains(c)
            || ('\u{2010}'..='\u{2015}').contains(&c)
            // Invisible marks for the direction of the text.
            || ('\u{200b}'..='\u{200f}').contains(&c)
            || ('\u{202a}'..='\u{202e}').contains(&c)
    };
    let raw: String = raw.chars().filter(|c| !mark(*c)).collect();
    let raw = raw.trim_start_matches('(');
    let abroad = raw.strip_prefix('+').or_else(|| raw.strip_prefix("00"));
    let rest = match abroad {
        Some(rest) => rest.replacen("(0)", "", 1),
        None => raw.to_string(),
    };
    let digits = rest.replace(['(', ')'], "");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let plus = if abroad.is_some() { "+" } else { "" };
    Some(format!("{plus}{digits}"))
}

/// Whether a number is long enough to mean one person.
fn is_key(phone: &str) -> bool {
    phone.bytes().filter(u8::is_ascii_digit).count() >= MIN_DIGITS
}

#[cfg(test)]
#[path = "contacts_tests.rs"]
mod tests;
