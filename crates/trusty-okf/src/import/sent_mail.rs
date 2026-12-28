//! Sent mails and the people they went to, written into one bundle. #14391
//!
//! Why: [`super::import`] makes one concept per source item under a path that
//! names the store and the thread. The mails and people that live trees hold
//! already have other IDs, and one mail also changes the people it names. So
//! this is a second writer over the same parts: the bundle lock, the
//! registry, the revision journal, the ledger and the `log.md` batch.
//! What: [`SentMailImport`] is handed whole months of mails, oldest first.
//! - IDs: `mail/<yyyy-mm>/<mail id>` and `people/<slug>-<8 hex>`, the hex
//!   being the start of the SHA-256 of the address. An entry that exists for
//!   a mail or an address keeps its ID.
//! - Ownership: a file is written only when its bytes are the newest ones the
//!   revision journal proves, or the ones a takeover list names. Any other
//!   file is left alone and counted; so is one that was removed.
//! - Restart: people are written before the mails that name them, and both
//!   before the ledger lines. A mail with no ledger line is asked for again,
//!   so a stopped run goes on to the tree of an unbroken one.
//! - An entry of an earlier import that is taken over keeps every byte; the
//!   run writes its own records only. A mail is written once and never
//!   again; a person changes when a new mail names them.
//! - A dry run takes the same path, keeps each entry in memory and writes
//!   nothing.
//! - A role mailbox has the type `Mailbox`, and an entry without a name the
//!   mark `name_status: unknown`, by the rules of [`names`]. #14461
//! - A recipient who is no person by the rule of [`skip`] gets no entry and
//!   no link; an entry they already have stays as it is. #14521
//! - A hidden mail stays hidden and counts for nobody; a hidden person can
//!   come back, by the rule in `sent_mail/hidden.rs`. #14537
//!
//! [`Counts`] hold numbers, and the IDs of the people who came back.
//! Test: `sent_mail_tests.rs` beside this file.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset, Utc};

use self::entry::{Named, Sent, day_of, hex, mail_of, person_item, slug, stamp, strings_of, text};
use self::skip::NotAPerson;
use super::apply::IMPORT_ACTOR;
use super::open::{Out, open_tree};
use crate::OkfError;
use crate::build::ledger::{ItemStatus, Ledger, LedgerRecord};
use crate::build::registry::{SourceRegistry, SourceSpec};
use crate::build::trust::{TRUST_KEY, TrustLabel};
use crate::bundle::commit::LogMode;
use crate::bundle::ops::failpoint;
use crate::bundle::paths::read_rel;
use crate::bundle::put::WriteKind;
use crate::bundle::record::instant_string;
use crate::bundle::tree::Tree;
use crate::format::concept::{Concept, link_values, parse_concept};
use crate::format::fields::Actor;
use crate::format::hash::bytes_hash;
use crate::format::id::ConceptId;
use crate::format::write::WriteMode;
use crate::state::revisions;

pub(super) mod entry;
mod hidden;
pub mod names;
pub mod skip;
mod takeover;

pub use takeover::Takeover;

/// The ledger fingerprint of a person: their content is not of the source.
const PERSON: &str = "person";
/// The bytes on disk are not the ones an import wrote.
pub(super) const BY_HAND: &str = "changed by hand";
/// No record says who wrote the file.
pub(super) const NOT_PROVEN: &str = "not proven to be from an import";
/// The ledger names the entry and its file is gone.
pub(super) const REMOVED: &str = "removed by hand";

/// One sent mail, ready to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMail {
    /// The mail's ID at its source: letters and digits.
    pub id: String,
    /// When it was sent.
    pub at: DateTime<Utc>,
    /// Its subject; may be empty.
    pub subject: String,
    /// `(name, lower-case address)`, one per address; the name may be empty.
    pub to: Vec<(String, String)>,
    /// The text its sender wrote; may be empty.
    pub text: String,
}

/// How many entries of one sort a run made, changed and found as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    /// Entries that did not exist.
    pub new: usize,
    /// Entries that existed and changed.
    pub changed: usize,
    /// Entries that were already as they should be.
    pub unchanged: usize,
    /// Entries left alone, and addresses that got no entry, by reason.
    pub left: BTreeMap<&'static str, usize>,
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    /// The mails.
    pub mails: Tally,
    /// The people those mails went to.
    pub people: Tally,
    /// The links from a mail to a person, over the mails not left alone.
    pub relations: usize,
    /// Among the changed people: the entry IDs of those who were hidden and
    /// are not any more. An ID holds a name: for the owner's report, no log.
    pub shown: BTreeSet<String>,
}

/// What the write of one entry did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    New,
    Changed,
    Same,
    Left(&'static str),
}

/// One import of sent mails into one bundle. See the module doc.
pub struct SentMailImport {
    root: PathBuf,
    store: SourceSpec,
    now: DateTime<FixedOffset>,
    /// `None` in a dry run.
    out: Option<Out>,
    ledger: Ledger,
    /// Per concept ID: the byte hashes on record, and whether each is an
    /// import's own.
    proofs: HashMap<String, HashMap<String, bool>>,
    /// The concept IDs the takeover list names.
    claimed: HashSet<String>,
    /// Mail ID to concept ID, for every mail in the tree.
    mails: HashMap<String, String>,
    /// Address to concept ID, for every person known.
    people: HashMap<String, String>,
    /// Address hash to concept ID, for a person whose file names no address.
    by_hash: HashMap<String, String>,
    /// The mail IDs that only a hidden entry holds.
    hidden_mails: HashSet<String>,
    /// Concept ID of each hidden person, and why a new mail does not bring
    /// them back; `None` when it does.
    hidden_people: HashMap<String, Option<&'static str>>,
    /// Mail ID to its day and the people it links to; no hidden mails.
    links: BTreeMap<String, (String, BTreeSet<String>)>,
    /// Per concept ID: the bytes with which an earlier import's file was
    /// taken over.
    adopted: HashMap<String, HashSet<String>>,
    /// The items a dry run would have put into the ledger for those files.
    settled: HashSet<String>,
    /// What a dry run would have written.
    staged: HashMap<String, Concept>,
    counts: Counts,
    /// The mails that count towards the relations.
    taken: BTreeSet<String>,
    /// The people written or left in this run.
    seen: BTreeMap<String, Change>,
    /// The addresses skipped in this run, each with its first reason.
    skipped: BTreeMap<String, NotAPerson>,
}

impl SentMailImport {
    /// Open the bundle in the folder `folder` of `parent` for one run.
    ///
    /// What: `takeover` names the files an earlier import wrote; one that
    /// still has a listed hash is recorded as an import's own and is not
    /// changed for the mails it already holds. With `dry` nothing is written, no lock file either.
    ///
    /// # Errors
    /// `PathEscape` when `parent`, the folder or anything in the tree is a
    /// link, before any write; a read, lock or recovery failure.
    /// Test: `a_link_anywhere_in_the_tree_is_refused_before_any_write`,
    /// `july_entries_are_taken_over_in_place`.
    pub fn open(
        parent: &Path,
        folder: &str,
        store: SourceSpec,
        takeover: &Takeover,
        dry: bool,
        now: DateTime<FixedOffset>,
    ) -> Result<SentMailImport, OkfError> {
        let opened = open_tree(parent, folder, "sent-mail", &store.id, dry, &now)?;
        let (root, tree, out) = (opened.root, opened.tree, opened.out);
        let mut proofs: HashMap<String, HashMap<String, bool>> = HashMap::new();
        let mut adopted: HashMap<String, HashSet<String>> = HashMap::new();
        if root.exists() {
            for l in revisions::read(&root)? {
                let own = l.is_proven() && l.is_source();
                if own && l.op_kind == takeover::ADOPT {
                    let all = adopted.entry(l.id.clone()).or_default();
                    all.insert(l.bytes.clone());
                }
                proofs.entry(l.id).or_default().insert(l.bytes, own);
            }
        }
        let mut run = SentMailImport {
            ledger: Ledger::load(&root, &store.id)?,
            root,
            store,
            now,
            out,
            proofs,
            claimed: HashSet::new(),
            mails: HashMap::new(),
            people: HashMap::new(),
            by_hash: HashMap::new(),
            hidden_mails: HashSet::new(),
            hidden_people: HashMap::new(),
            links: BTreeMap::new(),
            adopted,
            settled: HashSet::new(),
            staged: HashMap::new(),
            counts: Counts::default(),
            taken: BTreeSet::new(),
            seen: BTreeMap::new(),
            skipped: BTreeMap::new(),
        };
        let named = run.index(&tree);
        run.adopt(takeover)?;
        run.register()?;
        run.settle()?;
        run.recount(&named, &tree)?;
        Ok(run)
    }

    /// Learn the mails, people and links the tree holds; returns whom the
    /// hidden mails name.
    fn index(&mut self, tree: &Tree) -> BTreeSet<String> {
        // An unreadable file still holds its ID, so nothing is put over it.
        for id in &tree.unread {
            self.index_id(id, None);
        }
        let mut quoted = Vec::new();
        for e in &tree.entries {
            let item = e.entity.get_str("source_item_id");
            self.index_id(e.id.as_str(), item);
            let Some(mail) = mail_of(e.id.as_str()) else {
                // An address has one entry, also when its item ID is another.
                for address in strings_of(e.entity.frontmatter.get("addresses")) {
                    if e.id.as_str().starts_with("people/") {
                        let id = e.id.as_str().to_string();
                        quoted.push((names::unquote(&address).to_lowercase(), id.clone()));
                        self.people.entry(address.to_lowercase()).or_insert(id);
                    }
                }
                continue;
            };
            let to = e.entity.frontmatter.get("sent_to").map(link_values);
            let to = to.unwrap_or_default().into_iter();
            let to = to.filter(|t| t.starts_with("people/")).collect();
            let day = e.entity.get_str("source_timestamp").unwrap_or_default();
            self.links.insert(mail.to_string(), (day_of(day), to));
        }
        // #14461: an earlier import kept a quote as part of an address. An
        // entry with the address itself goes before such a one.
        for (address, id) in quoted {
            self.people.entry(address).or_insert(id);
        }
        self.index_hidden(tree)
    }

    fn index_id(&mut self, id: &str, item: Option<&str>) {
        if let Some(mail) = mail_of(id) {
            self.mails.insert(mail.to_string(), id.to_string());
        } else if let Some(name) = id.strip_prefix("people/") {
            if let Some(address) = item.and_then(|i| i.strip_prefix("to:")) {
                self.people.insert(address.to_string(), id.to_string());
            } else if let Some((_, hash)) = name.rsplit_once('-') {
                self.by_hash.insert(hash.to_string(), id.to_string());
            }
        }
    }

    /// Put the store into the bundle's source list.
    fn register(&mut self) -> Result<(), OkfError> {
        if self.out.is_some() {
            let mut registry = SourceRegistry::load(&self.root)?;
            if registry.upsert(self.store.clone()).1 {
                registry.save(&self.root)?;
                failpoint("sent-mail-registry")?;
            }
        }
        Ok(())
    }

    /// Whether the mail `id` must be read at its source. A `false` is final:
    /// the mail is counted, and must not be handed to [`Self::apply`].
    ///
    /// # Errors
    /// A read failure in the bundle.
    /// Test: `an_unchanged_second_run_writes_nothing`,
    /// `an_entry_changed_or_removed_by_hand_is_left_alone`,
    /// `a_hidden_mail_stays_hidden_and_names_nobody`.
    pub fn wants(&mut self, id: &str) -> Result<bool, OkfError> {
        if self.hidden_mails.contains(id) {
            self.leave_out(hidden::MAIL);
            return Ok(false);
        }
        let current = self.ledger.is_current(id, id) || self.settled.contains(id);
        let known = match self.mails.get(id) {
            Some(cid) => self.bytes(&ConceptId::parse(cid)?)?.map(|b| (cid, b)),
            None => None,
        };
        let left = match known {
            Some((cid, bytes)) => match self.standing(cid, &bytes_hash(&bytes)) {
                Ok(()) if current => {
                    self.counts.mails.unchanged += 1;
                    self.taken.insert(id.to_string());
                    return Ok(false);
                }
                Ok(()) => return Ok(true),
                Err(why) => why,
            },
            None if self.ledger.contains(id) => REMOVED,
            None => return Ok(true),
        };
        self.leave_out(left);
        Ok(false)
    }

    /// Count one mail that is not written, by `reason`.
    pub fn leave_out(&mut self, reason: &'static str) {
        *self.counts.mails.left.entry(reason).or_default() += 1;
    }

    /// Write one slice: the mails and the people they went to.
    ///
    /// What: a slice is a whole calendar month of the mails [`Self::wants`]
    /// asked for, so the most frequent name of a new person is the same
    /// after a restart. #14521: who is no person is judged for each mail by
    /// itself, so it does not depend on the order of the mails.
    ///
    /// # Errors
    /// Any write failure; the run must then end.
    /// Test: `a_run_stopped_at_any_step_goes_on_to_the_same_tree`,
    /// `an_automatic_unsubscribe_mail_makes_no_person`.
    pub fn apply(&mut self, mails: &[SentMail]) -> Result<(), OkfError> {
        let people = skip::people_of(mails, &mut self.skipped);
        let mut named: BTreeMap<&str, Named> = BTreeMap::new();
        for (name, address) in people.iter().flatten() {
            let who = named.entry(address).or_default();
            if !name.is_empty() && !name.contains('@') {
                *who.names.entry(name.clone()).or_default() += 1;
            }
        }
        for (address, who) in &named {
            let id = self.person_id(address, who);
            self.people.insert(address.to_string(), id);
        }
        for (m, to) in mails.iter().zip(&people) {
            let to = to.iter().filter_map(|(_, a)| self.people.get(a));
            // #14537: a link to somebody who stays hidden would lead nowhere.
            let to = to.filter(|id| self.stays_hidden(id).is_none()).cloned();
            let entry = (day_of(&stamp(m.at)), to.collect());
            // A mail that is in the tree stays, so its own links count.
            self.links.entry(m.id.clone()).or_insert(entry);
        }
        let sent = self.sent_to(named.keys().filter_map(|a| self.people.get(*a)));
        let mut records = Vec::new();
        for (address, who) in &named {
            records.extend(self.write_person(address, who, &sent)?);
        }
        for m in mails {
            records.extend(self.write_mail(m)?);
        }
        if self.out.is_some() {
            // People first: once a mail is on record, nobody asks for it
            // again, and its people would never be put on record.
            for record in records {
                failpoint("sent-mail-ledger")?;
                if !self.ledger.is_current(&record.item_id, &record.fingerprint) {
                    self.ledger.append(record)?;
                }
            }
        }
        Ok(())
    }

    /// End the run: write the `log.md` entries and return the counts.
    ///
    /// # Errors
    /// A write failure of `log.md`; the next run then writes the entries.
    /// Test: `a_dry_run_counts_the_same_and_writes_nothing`.
    pub fn finish(mut self) -> Result<Counts, OkfError> {
        if let Some(Out { bundle, batch }) = &mut self.out {
            batch.flush_now(bundle)?;
        }
        let mut met: BTreeSet<&String> = BTreeSet::new();
        for (_, to) in self.taken.iter().filter_map(|m| self.links.get(m)) {
            self.counts.relations += to.len();
            met.extend(to);
        }
        let tally = &mut self.counts.people;
        for change in self.seen.values() {
            match change {
                Change::New => tally.new += 1,
                Change::Changed => tally.changed += 1,
                Change::Same => tally.unchanged += 1,
                Change::Left(why) => *tally.left.entry(*why).or_default() += 1,
            }
        }
        // Who also got a mail that counts, in this run or an earlier one, is
        // counted with the entries and not as skipped.
        for (address, why) in &self.skipped {
            let id = self.people.get(address);
            if !id.is_some_and(|id| self.seen.contains_key(id) || met.contains(id)) {
                *tally.left.entry(why.reason()).or_default() += 1;
            }
        }
        // People only the unchanged mails name.
        tally.unchanged += met
            .iter()
            .filter(|p| !self.seen.contains_key(p.as_str()))
            .count();
        Ok(self.counts)
    }

    /// The concept ID of the person at `address`: the one they have, or a new
    /// one from their most frequent name.
    fn person_id(&self, address: &str, who: &Named) -> String {
        if let Some(id) = self.people.get(address) {
            return id.clone();
        }
        let hash = &hex(address)[..8];
        if let Some(id) = self.by_hash.get(hash) {
            return id.clone();
        }
        match self.ledger.get(&person_item(address)) {
            Some(record) => record.entity.clone(),
            None => format!("people/{}-{hash}", slug(who.title(address))),
        }
    }

    /// For each person of `ids`, the mails in the tree that link to them.
    fn sent_to<'a>(&self, ids: impl Iterator<Item = &'a String>) -> HashMap<String, Sent> {
        let mut out: HashMap<String, Sent> = ids.map(|id| (id.clone(), Sent::default())).collect();
        for (day, to) in self.links.values() {
            for id in to {
                let Some(s) = out.get_mut(id) else {
                    continue;
                };
                if s.count == 0 || *day < s.first {
                    s.first.clone_from(day);
                }
                if *day > s.last {
                    s.last.clone_from(day);
                }
                s.count += 1;
            }
        }
        out
    }

    /// Create or update one person; the ledger line unless they are left.
    ///
    /// What: #14537: one write takes the hidden mark off and sets the count,
    /// so a failure leaves the old file or the new one.
    /// Test: `july_entries_are_taken_over_in_place`,
    /// `a_hidden_person_comes_back_with_a_new_mail_under_one_id`,
    /// `a_stop_while_a_person_comes_back_leaves_no_dead_link`.
    fn write_person(
        &mut self,
        address: &str,
        who: &Named,
        sent: &HashMap<String, Sent>,
    ) -> Result<Option<LedgerRecord>, OkfError> {
        let Some(id) = self.people.get(address).cloned() else {
            return Ok(None);
        };
        let item = person_item(address);
        let cid = ConceptId::parse(&id)?;
        let (found, back) = self.find(&cid, &item)?;
        let old = match found {
            Ok(old) => old,
            Err(why) => {
                self.seen.insert(id, Change::Left(why));
                return Ok(None);
            }
        };
        let none = Sent::default();
        let s = sent.get(&id).unwrap_or(&none);
        // #14537: a mail in the tree keeps its links, so it can name somebody
        // today whom no entry links to: no count of 0, no empty day.
        if s.count == 0 {
            let left = Change::Left(hidden::NO_MAIL);
            self.seen.entry(id).or_insert(left);
            return Ok(None);
        }
        let mut next = entry::start(old.as_ref(), &cid, "Person");
        if old.is_none() {
            self.provenance(&mut next, &item);
        }
        next.set("source_timestamp", text(&s.last));
        entry::person(&mut next, address, who, s);
        if back {
            hidden::show(&mut next);
        }
        let change = self.save(&cid, next, old.as_ref())?;
        if back {
            self.hidden_people.remove(&id);
            self.counts.shown.insert(id.clone());
        }
        // A person met in an earlier slice stays what they were then; one
        // the recount left is written after all. #14537
        let first = self.seen.entry(id.clone()).or_insert(change);
        if matches!(*first, Change::Same | Change::Left(_)) {
            *first = change;
        }
        Ok(Some(self.record(item, PERSON, id, None)))
    }

    /// Create one mail; the ledger line unless the mail is left.
    ///
    /// Why: a mail does not change at its source, so an entry an import wrote
    /// stays as it is. A file that somebody changed, removed or made since
    /// [`Self::wants`] looked at it is left alone.
    /// Test: `an_edit_during_the_run_is_left_alone`.
    fn write_mail(&mut self, m: &SentMail) -> Result<Option<LedgerRecord>, OkfError> {
        let at = stamp(m.at);
        let id = match self.mails.get(&m.id) {
            Some(id) => id.clone(),
            None => format!("mail/{}/{}", &at[..7], m.id),
        };
        let cid = ConceptId::parse(&id)?;
        match self.load(&cid, &m.id)? {
            Err(why) => {
                self.leave_out(why);
                return Ok(None);
            }
            Ok(Some(_)) => self.counts.mails.unchanged += 1,
            Ok(None) => {
                let mut next = entry::start(None, &cid, "Message");
                self.provenance(&mut next, &m.id);
                next.set("source_timestamp", text(&at));
                if let Some((_, to)) = self.links.get(&m.id) {
                    entry::message(&mut next, m, to);
                }
                self.save(&cid, next, None)?;
                self.counts.mails.new += 1;
            }
        }
        self.mails.insert(m.id.clone(), id.clone());
        self.taken.insert(m.id.clone());
        Ok(Some(self.record(m.id.clone(), &m.id, id, Some(at))))
    }

    /// The keys that say where a new entry comes from.
    fn provenance(&self, c: &mut Concept, item: &str) {
        c.set("source_id", text(&self.store.id));
        c.set("source_kind", text(self.store.kind()));
        c.set("source_item_id", text(item));
        let trust = TrustLabel::for_source(&self.store);
        c.set(TRUST_KEY, text(trust.as_str()));
    }

    fn record(
        &self,
        item: String,
        fingerprint: &str,
        entity: String,
        at: Option<String>,
    ) -> LedgerRecord {
        LedgerRecord {
            item_id: item,
            fingerprint: fingerprint.to_string(),
            entity,
            ingested_at: instant_string(&self.now),
            timestamp: at,
            status: ItemStatus::Ingested,
        }
    }

    /// The entry `id` as it is, `None` when it is new, or why it is left.
    fn load(
        &self,
        id: &ConceptId,
        item: &str,
    ) -> Result<Result<Option<Concept>, &'static str>, OkfError> {
        if self.staged.contains_key(id.as_str()) {
            return self.read(id).map(Ok);
        }
        let Some(bytes) = self.bytes(id)? else {
            return Ok(match self.ledger.contains(item) {
                true => Err(REMOVED),
                false => Ok(None),
            });
        };
        match self.standing(id.as_str(), &bytes_hash(&bytes)) {
            Ok(()) => self.read(id).map(Ok),
            Err(why) => Ok(Err(why)),
        }
    }

    fn read(&self, id: &ConceptId) -> Result<Option<Concept>, OkfError> {
        if let Some(c) = self.staged.get(id.as_str()) {
            return Ok(Some(c.clone()));
        }
        let Some(bytes) = self.bytes(id)? else {
            return Ok(None);
        };
        let (c, _) = parse_concept(id.clone(), &String::from_utf8_lossy(&bytes))?;
        Ok(Some(c))
    }

    fn bytes(&self, id: &ConceptId) -> Result<Option<Vec<u8>>, OkfError> {
        if !self.root.exists() {
            return Ok(None);
        }
        read_rel(&self.root, &id.file_name())
    }

    /// Whether the bytes with the hash `disk` are an import's own.
    fn standing(&self, id: &str, disk: &str) -> Result<(), &'static str> {
        let known = self.proofs.get(id);
        match known.and_then(|k| k.get(disk)) {
            Some(true) => Ok(()),
            None if known.is_none() && !self.claimed.contains(id) => Err(NOT_PROVEN),
            _ => Err(BY_HAND),
        }
    }

    fn own(&mut self, id: &str, disk: String) {
        let known = self.proofs.entry(id.to_string()).or_default();
        known.insert(disk, true);
    }

    /// Write `next` unless it is what `old` is.
    fn save(
        &mut self,
        id: &ConceptId,
        next: Concept,
        old: Option<&Concept>,
    ) -> Result<Change, OkfError> {
        if old.is_some_and(|o| o.values() == next.values() && o.body == next.body) {
            return Ok(Change::Same);
        }
        match &mut self.out {
            None => {
                self.staged.insert(id.as_str().to_string(), next);
            }
            Some(Out { bundle, batch }) => {
                bundle.put_inner(
                    next,
                    &Actor::parse(IMPORT_ACTOR),
                    false,
                    WriteMode::Lenient,
                    &self.now,
                    WriteKind::SourceReingest,
                    LogMode::Defer(batch),
                )?;
                if let Some(bytes) = self.bytes(id)? {
                    self.own(id.as_str(), bytes_hash(&bytes));
                }
            }
        }
        Ok(match old {
            Some(_) => Change::Changed,
            None => Change::New,
        })
    }
}

#[cfg(test)]
#[path = "sent_mail_tests.rs"]
mod tests;
