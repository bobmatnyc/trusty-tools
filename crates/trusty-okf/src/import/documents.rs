//! Documents of an own Drive, written into one bundle, and their undo. #14482
//!
//! Why: a document changes and is renamed at its source, a mail does not. So
//! the entry follows the file ID and not the name, a new text replaces the
//! old one, and a person's edit of the entry stays.
//! What: [`DocumentImport`] over the parts of the sent-mail writer.
//! - ID: `documents/<slug>-<8 hex>`, the hex being the start of the SHA-256 of
//!   the file ID. The entry of a file keeps its ID when the file is renamed.
//! - Ownership: a file of the tree is written only when its bytes are the
//!   newest ones the revision journal proves; any other one is left alone.
//! - Undo: before a write, one line with the old text goes into the list of
//!   the run, `_sources/undo/<run>.jsonl`. [`DocumentImport::undo`] reads that
//!   one list, puts the old text back byte for byte or takes a new entry
//!   away, and only while the entry still is what the run wrote. The ledger
//!   then says so, and a later import may write the document again.
//! - Restart: the undo line, the entry, then the ledger line. A document with
//!   no ledger line is asked for again and finds its own entry.
//!
//! No link goes into the entry: the text and the name are of the source and
//! stay text.
//! Test: `documents_tests.rs` beside this file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use serde_yaml::Mapping;

use super::apply::IMPORT_ACTOR;
use super::open::{Out, open_tree};
use super::sent_mail::entry::{hex, slug, stamp, text};
use super::sent_mail::{BY_HAND, NOT_PROVEN, REMOVED};
use crate::OkfError;
use crate::build::jsonl::read_journal;
use crate::build::ledger::{ItemStatus, Ledger, LedgerRecord};
use crate::build::registry::{SourceRegistry, SourceSpec};
use crate::build::trust::{TRUST_KEY, TrustLabel};
use crate::bundle::commit::LogMode;
use crate::bundle::ops::{self, OpKind, OpPlan, failpoint};
use crate::bundle::paths::{append_line, confined_file, read_rel};
use crate::bundle::put::WriteKind;
use crate::bundle::record::instant_string;
use crate::format::concept::{Concept, parse_concept};
use crate::format::fields::Actor;
use crate::format::hash::{bytes_hash, content_hash};
use crate::format::id::ConceptId;
use crate::format::write::WriteMode;
use crate::state::revisions::{self, REVISIONS_REL, RevisionLine};

/// The folder of the entries.
const FOLDER: &str = "documents";
/// The folder of the undo lists.
const UNDO: &str = "_sources/undo";
/// The run ID's first word.
const RUN: &str = "documents";

/// One document, ready to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The file's ID at its source.
    pub file: String,
    /// Its name; may be empty.
    pub title: String,
    /// The word for its sort, such as `google-doc`.
    pub kind: &'static str,
    /// The address that shows it in a browser.
    pub link: String,
    /// When it last changed at its source.
    pub modified: DateTime<Utc>,
    /// Its text, cut to the size the caller allows.
    pub text: String,
}

/// What stands in the tree for one document, or what a write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// No entry yet; the write made one.
    New,
    /// An entry of an earlier version; the write replaced it.
    Changed,
    /// The entry is as it should be.
    Present,
    /// The entry is left alone, for this reason.
    Left(&'static str),
}

/// What an undo did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undone {
    /// Entries the run had made; they are gone.
    pub removed: usize,
    /// Entries that have their text of before the run again.
    pub restored: usize,
    /// Entries that already were as before the run.
    pub already: usize,
    /// Entries that somebody or a later run changed since; left alone.
    pub left: usize,
}

/// One line of an undo list: the entry before the write.
#[derive(Serialize, Deserialize)]
struct UndoLine {
    id: String,
    item: String,
    /// The whole old file; `None` when there was none.
    before: Option<String>,
}

/// One import of documents into one bundle. See the module doc.
pub struct DocumentImport {
    root: PathBuf,
    store: SourceSpec,
    now: DateTime<FixedOffset>,
    /// `None` in a dry run.
    out: Option<Out>,
    ledger: Ledger,
    /// Every line of the revision journal, by concept ID.
    lines: HashMap<String, Vec<RevisionLine>>,
    /// File ID to concept ID, for every document of this store in the tree.
    known: HashMap<String, String>,
    /// Concept ID to file ID, for every entry; empty for a foreign one.
    taken: HashMap<String, String>,
    wrote: bool,
}

impl DocumentImport {
    /// Open the bundle in the folder `folder` of `parent` for one run. With
    /// `dry` nothing is written, no lock file either.
    ///
    /// # Errors
    /// `PathEscape` when `parent`, the folder or anything in the tree is a
    /// link, before any write; a read, lock or recovery failure.
    /// Test: `a_dry_run_of_documents_writes_nothing`.
    pub fn open(
        parent: &Path,
        folder: &str,
        store: SourceSpec,
        dry: bool,
        now: DateTime<FixedOffset>,
    ) -> Result<DocumentImport, OkfError> {
        let opened = open_tree(parent, folder, RUN, &store.id, dry, &now)?;
        let root = opened.root;
        let mut lines: HashMap<String, Vec<RevisionLine>> = HashMap::new();
        if root.exists() {
            for l in revisions::read(&root)? {
                lines.entry(l.id.clone()).or_default().push(l);
            }
        }
        let ledger = Ledger::load(&root, &store.id)?;
        let (mut known, mut taken) = (HashMap::new(), HashMap::new());
        for r in ledger.records() {
            known.insert(r.item_id.clone(), r.entity.clone());
            taken.insert(r.entity.clone(), r.item_id.clone());
        }
        // An unreadable file still holds its ID, so nothing is put over it.
        for id in opened.tree.unread {
            taken.entry(id).or_default();
        }
        for e in &opened.tree.entries {
            let id = e.id.as_str().to_string();
            let own = e.entity.get_str("source_id") == Some(store.id.as_str());
            match e.entity.get_str("source_item_id").filter(|_| own) {
                Some(file) => {
                    // An entry whose ledger line was lost in a stop.
                    known.entry(file.to_string()).or_insert(id.clone());
                    taken.entry(id).or_insert(file.to_string());
                }
                None => {
                    taken.entry(id).or_default();
                }
            }
        }
        Ok(DocumentImport {
            root,
            store,
            now,
            out: opened.out,
            ledger,
            lines,
            known,
            taken,
            wrote: false,
        })
    }

    /// The name of this run, which names its undo list; `None` until the run
    /// has written an entry.
    pub fn run_name(&self) -> Option<&str> {
        let out = self.out.as_ref().filter(|_| self.wrote);
        out.map(|o| o.batch.run())
    }

    /// What the tree holds for the version `version` of the file `file`: only
    /// `New` and `Changed` must be read at the source.
    ///
    /// # Errors
    /// A read failure in the bundle.
    /// Test: `a_second_run_over_the_same_documents_writes_nothing`,
    /// `a_document_changed_or_removed_by_hand_is_left_alone`.
    pub fn state(&self, file: &str, version: &str) -> Result<State, OkfError> {
        let Some(id) = self.known.get(file) else {
            return Ok(State::New);
        };
        let Some(bytes) = self.bytes(id)? else {
            let live = |r: &LedgerRecord| r.status == ItemStatus::Ingested;
            return Ok(match self.ledger.get(file).is_some_and(live) {
                true => State::Left(REMOVED),
                false => State::New,
            });
        };
        Ok(match self.standing(id, &bytes_hash(&bytes)) {
            Err(why) => State::Left(why),
            Ok(()) if self.ledger.is_current(file, version) => State::Present,
            Ok(()) => State::Changed,
        })
    }

    /// Write the version `version` of one document; its entry is looked at
    /// again, so an edit made during the run is left alone.
    ///
    /// # Errors
    /// Any write failure; the run must then end.
    /// Test: `a_document_run_stopped_at_any_step_goes_on_to_the_same_tree`,
    /// `a_changed_and_renamed_document_keeps_its_id`.
    pub fn apply(&mut self, doc: &Document, version: &str) -> Result<State, OkfError> {
        let was = self.state(&doc.file, version)?;
        if self.out.is_none() || !matches!(was, State::New | State::Changed) {
            return Ok(was);
        }
        self.register()?;
        let id = match self.known.get(&doc.file) {
            Some(id) => id.clone(),
            None => self.new_id(doc),
        };
        let cid = ConceptId::parse(&id)?;
        let before = self.bytes(&id)?;
        let old = before.as_deref().map(|b| parse(&cid, b)).transpose()?;
        let next = self.entry(&cid, doc, old.as_ref());
        let same = |o: &Concept| o.values() == next.values() && o.body == next.body;
        let done = if old.as_ref().is_some_and(same) {
            State::Present
        } else {
            self.write(&cid, doc, before, next)?;
            was
        };
        self.known.insert(doc.file.clone(), id.clone());
        self.taken.insert(id.clone(), doc.file.clone());
        failpoint("document-ledger")?;
        self.ledger.append(LedgerRecord {
            item_id: doc.file.clone(),
            fingerprint: version.to_string(),
            entity: id,
            ingested_at: instant_string(&self.now),
            timestamp: Some(stamp(doc.modified)),
            status: ItemStatus::Ingested,
        })?;
        Ok(done)
    }

    /// End the run: write the `log.md` entries.
    ///
    /// # Errors
    /// A write failure of `log.md`; the next run then writes the entries.
    pub fn finish(mut self) -> Result<(), OkfError> {
        if let Some(Out { bundle, batch }) = &mut self.out {
            batch.flush_now(bundle)?;
        }
        Ok(())
    }

    /// Take back what the run `run` wrote; see the module doc.
    ///
    /// What: `None` when the bundle has no undo list of that name. An undo
    /// that was stopped goes on when it is asked for again.
    ///
    /// # Errors
    /// `Parse` for a damaged list, before any change; any write failure.
    /// Test: `an_undo_puts_every_byte_back`,
    /// `an_undo_leaves_later_changes_alone`.
    pub fn undo(&mut self, run: &str) -> Result<Option<Undone>, OkfError> {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if run.is_empty() || !run.bytes().all(plain) {
            return Ok(None);
        }
        let list = confined_file(&self.root, &undo_rel(run))?;
        if !list.exists() {
            return Ok(None);
        }
        let list = read_journal::<UndoLine>(&list)?;
        // A torn last line belongs to a write that never began.
        if list.malformed > usize::from(list.needs_newline) {
            return Err(OkfError::Parse {
                path: undo_rel(run).into(),
                line: None,
                message: "a line of the undo list is damaged".into(),
            });
        }
        let mut done = Undone::default();
        let mut seen = HashSet::new();
        // The first line of an entry holds its text of before the run.
        for line in list.records {
            if seen.insert(line.id.clone()) {
                self.undo_one(run, line, &mut done)?;
            }
        }
        Ok(Some(done))
    }

    fn undo_one(&mut self, run: &str, line: UndoLine, done: &mut Undone) -> Result<(), OkfError> {
        let cid = ConceptId::parse(&line.id)?;
        let disk = self.bytes(&line.id)?;
        let before = line.before.map(String::into_bytes);
        if disk == before {
            done.already += 1;
            return self.forget(&line.item);
        }
        let own = self.lines.get(&line.id).and_then(|all| {
            let last = all.iter().rev().find(|l| l.run == run);
            last.map(|l| l.bytes.clone())
        });
        let hash = disk.as_deref().map(bytes_hash);
        if own.is_none() || own != hash {
            done.left += 1;
            return Ok(());
        }
        let Some(Out { bundle, batch }) = &mut self.out else {
            return Ok(());
        };
        let file = cid.file_name();
        bundle.check_recovery(std::slice::from_ref(&file))?;
        let at = instant_string(&self.now);
        let mut op = OpPlan::new(OpKind::Ingest, &at, IMPORT_ACTOR);
        let what = match &before {
            Some(old) => {
                // The old bytes are on record again as an import's own.
                let rev = RevisionLine {
                    id: line.id.clone(),
                    content: content_hash(&parse(&cid, old)?).as_str().to_string(),
                    bytes: bytes_hash(old),
                    op_kind: "ingest".into(),
                    now: at.clone(),
                    run: String::new(),
                    op: None,
                    step: None,
                    proven: Some(true),
                    origin: Some(revisions::ORIGIN_SOURCE.into()),
                };
                let value = serde_json::to_value(&rev).map_err(|e| bad_line(&e))?;
                op.append(REVISIONS_REL, value);
                done.restored += 1;
                "**Undo** the text of before an import is back in"
            }
            None => {
                done.removed += 1;
                "**Undo** the entry an import had made is gone:"
            }
        };
        op.file(&file, disk, before);
        batch.record(bundle, &file, &format!("{what} `{file}`"), &self.now, hash)?;
        let lock = bundle.write_lock()?;
        ops::run(bundle, op)?;
        drop(lock);
        failpoint("document-undone")?;
        self.forget(&line.item)
    }

    /// Say in the ledger that the item is no longer imported, so that a later
    /// import takes it up again.
    fn forget(&mut self, item: &str) -> Result<(), OkfError> {
        let record = self.ledger.get(item).cloned();
        match record.filter(|r| r.status == ItemStatus::Ingested) {
            Some(record) if self.out.is_some() => self.ledger.append(LedgerRecord {
                ingested_at: instant_string(&self.now),
                status: ItemStatus::Tombstoned,
                ..record
            }),
            _ => Ok(()),
        }
    }

    /// Put the store into the bundle's source list, once per run.
    fn register(&mut self) -> Result<(), OkfError> {
        if !self.wrote {
            let mut registry = SourceRegistry::load(&self.root)?;
            if registry.upsert(self.store.clone()).1 {
                registry.save(&self.root)?;
                failpoint("document-registry")?;
            }
        }
        Ok(())
    }

    /// A concept ID for a document that has none, and that nothing else has.
    fn new_id(&self, doc: &Document) -> String {
        let hash = hex(&doc.file);
        let id = |n: usize| format!("{FOLDER}/{}-{}", slug(&doc.title), &hash[..n]);
        // Two files whose hashes start alike and that have one name.
        let free = |id: &String| self.taken.get(id).is_none_or(|f| *f == doc.file);
        Some(id(8)).filter(free).unwrap_or_else(|| id(hash.len()))
    }

    /// The entry for `doc`: over `old`, every key this import does not own
    /// stays.
    fn entry(&self, id: &ConceptId, doc: &Document, old: Option<&Concept>) -> Concept {
        let mut c = old.cloned().unwrap_or_else(|| {
            let mut c = Concept::new(id.clone(), Mapping::new(), String::new());
            c.set("type", text("Document"));
            c
        });
        let or = |s: &str, none: &str| if s.is_empty() { none } else { s }.to_string();
        let title = doc.title.split_whitespace().collect::<Vec<_>>().join(" ");
        c.set("title", text(&or(&title, "(no name)")));
        c.set("document_kind", text(doc.kind));
        c.set("resource", text(&doc.link));
        c.set("source_id", text(&self.store.id));
        c.set("source_kind", text(self.store.kind()));
        c.set("source_item_id", text(&doc.file));
        c.set("source_timestamp", text(&stamp(doc.modified)));
        let trust = TrustLabel::for_source(&self.store);
        c.set(TRUST_KEY, text(trust.as_str()));
        c.body = format!("\n{}\n", or(doc.text.trim(), "(no text)"));
        c
    }

    /// The undo line, then the entry.
    fn write(
        &mut self,
        id: &ConceptId,
        doc: &Document,
        before: Option<Vec<u8>>,
        next: Concept,
    ) -> Result<(), OkfError> {
        let Some(Out { bundle, batch }) = &mut self.out else {
            return Ok(());
        };
        let line = UndoLine {
            id: id.as_str().to_string(),
            item: doc.file.clone(),
            // The bytes are proven to be an import's own, so they are text.
            before: before.map(|b| String::from_utf8_lossy(&b).into_owned()),
        };
        let json = serde_json::to_string(&line).map_err(|e| bad_line(&e))?;
        self.wrote = true;
        append_line(&self.root, &undo_rel(batch.run()), &json)?;
        failpoint("document-undo-line")?;
        bundle.put_inner(
            next,
            &Actor::parse(IMPORT_ACTOR),
            false,
            WriteMode::Lenient,
            &self.now,
            WriteKind::SourceReingest,
            LogMode::Defer(batch),
        )?;
        Ok(())
    }

    fn bytes(&self, id: &str) -> Result<Option<Vec<u8>>, OkfError> {
        if !self.root.exists() {
            return Ok(None);
        }
        read_rel(&self.root, &ConceptId::parse(id)?.file_name())
    }

    /// Whether the bytes with the hash `disk` are an import's own.
    fn standing(&self, id: &str, disk: &str) -> Result<(), &'static str> {
        let Some(all) = self.lines.get(id) else {
            return Err(NOT_PROVEN);
        };
        match all.iter().rev().find(|l| l.bytes == disk) {
            Some(l) if l.is_proven() && l.is_source() => Ok(()),
            _ => Err(BY_HAND),
        }
    }
}

/// Where the undo list of the run `run` stands in the bundle.
fn undo_rel(run: &str) -> String {
    format!("{UNDO}/{run}.jsonl")
}

fn parse(id: &ConceptId, bytes: &[u8]) -> Result<Concept, OkfError> {
    Ok(parse_concept(id.clone(), &String::from_utf8_lossy(bytes))?.0)
}

fn bad_line(e: &serde_json::Error) -> OkfError {
    OkfError::Parse {
        path: UNDO.into(),
        line: None,
        message: e.to_string(),
    }
}

#[cfg(test)]
#[path = "documents_tests.rs"]
mod tests;
